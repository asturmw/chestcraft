//! Small copies of JPEG photos straight from the compressed data. A JPEG stores every 8×8
//! block as frequencies, the first one being the block's average. A thumbnail of a camera
//! picture needs little more than that: one sample per block (the picture at 1/8 of its
//! size) or two per block edge (1/4). The other frequencies are only stepped over, several
//! at a time, and never become pixels, so neither the full picture nor the file is ever in
//! memory.
//!
//! Covers what cameras and phones write: 8-bit Huffman-coded gray or YCbCr, baseline or
//! progressive (1/4 only for baseline files with full color resolution). Everything else
//! (CMYK, RGB, arithmetic coding, damaged or truncated files, pictures too small for these
//! scales) is an error, and the caller takes the complete decoder instead.

use std::io::BufRead;

/// Why the file needs the complete decoder.
#[derive(Debug)]
pub struct Unfit(#[allow(dead_code, reason = "for Debug output")] &'static str);

type Result<T> = std::result::Result<T, Unfit>;

/// A picture at a fraction of its size.
pub struct Reduced {
    /// Size of the picture in the file.
    pub full: (u32, u32),
    /// Samples of the first plane per pixel in the file, along an edge.
    pub scale: f64,
    /// One gray (`planes.len() == 1`) or three YCbCr planes, each covering the whole picture.
    pub planes: Vec<Plane>,
    /// The EXIF block (TIFF structure) of the file.
    pub exif: Option<Vec<u8>>,
}

pub struct Plane {
    pub width: u32,
    pub height: u32,
    /// `width * height` samples.
    pub samples: Vec<u8>,
}

/// Scans in one file; real ones have about ten.
const MAX_SCANS: usize = 100;
/// Bits looked up at once: AC and DC codes.
const AC_BITS: u32 = 11;
const DC_BITS: u32 = 9;

/// Decode at the smallest of the scales 1/8 and 1/4 that keeps the longest edge at `px` or
/// more. Pictures over `max_edge` are refused.
pub fn decode(src: impl BufRead, px: u32, max_edge: u32) -> Result<Reduced> {
    let mut d = Decoder {
        bits: Bits::new(src),
        quant: [[0; 5]; 4],
        dc: [const { None }; 4],
        ac: [const { None }; 4],
        frame: None,
        restart: 0,
        other_colors: false,
    };
    let exif = d.run(px, max_edge)?;
    let frame = d.frame.ok_or(Unfit("no picture"))?;
    let planes = frame.comps.iter().map(|c| c.plane()).collect();
    Ok(Reduced {
        full: (frame.width as u32, frame.height as u32),
        scale: frame.side as f64 / 8.0,
        planes,
        exif,
    })
}

struct Decoder<S> {
    bits: Bits<S>,
    /// The first five values of each quantization table, in zigzag order.
    quant: [[i32; 5]; 4],
    dc: [Option<Table>; 4],
    ac: [Option<Table>; 4],
    frame: Option<Frame>,
    /// Restart interval in MCUs, 0 = none.
    restart: usize,
    /// Three components would not be YCbCr.
    other_colors: bool,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    /// Samples per block edge: 1 or 2.
    side: usize,
    comps: Vec<Component>,
}

struct Component {
    id: u8,
    /// Sampling factors (blocks per MCU).
    h: usize,
    v: usize,
    quant: usize,
    q: [i32; 5],
    /// Blocks that hold picture, and blocks including the padding of the last MCUs.
    used: (usize, usize),
    blocks: (usize, usize),
    /// Like the frame's, but 2 for color planes stored smaller than the brightness.
    side: usize,
    /// Samples (side 2), or coefficients still to be multiplied with `q[0]` (side 1).
    data: Vec<i16>,
    /// Size of the plane without padding.
    size: (usize, usize),
    done: bool,
}

/// What a scan holds for one component.
struct ScanPart {
    comp: usize,
    dc: usize,
    ac: usize,
}

impl Component {
    fn stride(&self) -> usize {
        self.blocks.0 * self.side
    }

    fn plane(&self) -> Plane {
        let (w, h) = self.size;
        let mut samples = Vec::with_capacity(w * h);
        for row in self.data.chunks_exact(self.stride()).take(h) {
            if self.side == 1 {
                samples.extend(
                    row[..w]
                        .iter()
                        .map(|c| level(i32::from(*c) * self.q[0]) as u8),
                );
            } else {
                samples.extend(row[..w].iter().map(|s| *s as u8));
            }
        }
        Plane {
            width: w as u32,
            height: h as u32,
            samples,
        }
    }
}

/// The sample value (0–255) of a sum of dequantized coefficients.
#[inline(always)]
fn level(sum: i32) -> i16 {
    ((sum.wrapping_add(4) >> 3) + 128).clamp(0, 255) as i16
}

fn be16(b: &[u8]) -> usize {
    usize::from(b[0]) << 8 | usize::from(b[1])
}

impl<S: BufRead> Decoder<S> {
    /// Read the file up to the last scan that matters. Returns the EXIF block.
    fn run(&mut self, px: u32, max_edge: u32) -> Result<Option<Vec<u8>>> {
        if self.bits.header::<2>()? != [0xff, 0xd8] {
            return Err(Unfit("not a JPEG"));
        }
        let mut exif = None;
        let mut scans = 0;
        // The marker that ended the last scan.
        let mut pending = None;
        loop {
            let marker = match pending.take() {
                Some(m) => m,
                None => self.bits.next_marker()?,
            };
            if marker == 0xd9 {
                return Err(Unfit("components missing"));
            }
            let len = be16(&self.bits.header::<2>()?)
                .checked_sub(2)
                .ok_or(Unfit("segment length"))?;
            let mut segment = vec![0; len];
            self.bits.read(&mut segment)?;
            match marker {
                0xc0..=0xc2 => self.frame(&segment, marker == 0xc2, px, max_edge)?,
                0xc4 => self.huffman_tables(&segment)?,
                0xc3 | 0xc5..=0xcf => return Err(Unfit("coding")),
                0xdb => self.quant_tables(&segment)?,
                0xdd if len == 2 => self.restart = be16(&segment),
                0xdd => return Err(Unfit("restart interval")),
                0xe1 if exif.is_none() => {
                    exif = segment.strip_prefix(b"Exif\0\0").map(<[u8]>::to_vec);
                }
                // Adobe's marker names the color space: 1 = YCbCr.
                0xee if segment.starts_with(b"Adobe") => {
                    self.other_colors = segment.get(11) != Some(&1);
                }
                0xda => {
                    scans += 1;
                    if scans > MAX_SCANS {
                        return Err(Unfit("too many scans"));
                    }
                    self.scan(&segment)?;
                    let frame = self.frame.as_ref().ok_or(Unfit("scan before frame"))?;
                    if frame.comps.iter().all(|c| c.done) {
                        return Ok(exif);
                    }
                    // Skipped scans may have restart markers in their data.
                    pending = Some(loop {
                        let marker = self.bits.end_of_scan()?;
                        if !(0xd0..=0xd7).contains(&marker) {
                            break marker;
                        }
                    });
                }
                _ => {}
            }
        }
    }

    fn quant_tables(&mut self, mut s: &[u8]) -> Result<()> {
        while let [head, rest @ ..] = s {
            let (wide, slot) = (usize::from(head >> 4), usize::from(head & 15));
            let size = 64 * (wide + 1);
            if wide > 1 || slot > 3 || rest.len() < size {
                return Err(Unfit("quantization table"));
            }
            for (i, v) in self.quant[slot].iter_mut().enumerate() {
                *v = match wide {
                    0 => i32::from(rest[i]),
                    _ => be16(&rest[2 * i..]) as i32,
                };
            }
            s = &rest[size..];
        }
        Ok(())
    }

    fn huffman_tables(&mut self, mut s: &[u8]) -> Result<()> {
        while let [head, rest @ ..] = s {
            let (class, slot) = (head >> 4, usize::from(head & 15));
            let Some((counts, rest)) = rest.split_first_chunk::<16>() else {
                return Err(Unfit("Huffman table"));
            };
            let n = counts.iter().map(|c| usize::from(*c)).sum();
            if class > 1 || slot > 3 || n > 256 || rest.len() < n {
                return Err(Unfit("Huffman table"));
            }
            let table = Table::new(counts, &rest[..n])?;
            if class == 0 {
                self.dc[slot] = Some(table);
            } else {
                self.ac[slot] = Some(table);
            }
            s = &rest[n..];
        }
        Ok(())
    }

    fn frame(&mut self, s: &[u8], progressive: bool, px: u32, max_edge: u32) -> Result<()> {
        if self.frame.is_some() || s.len() < 6 || s[0] != 8 {
            return Err(Unfit("frame header"));
        }
        let (height, width) = (be16(&s[1..]), be16(&s[3..]));
        let n = usize::from(s[5]);
        if width == 0 || height == 0 || !matches!(n, 1 | 3) || s.len() != 6 + 3 * n {
            return Err(Unfit("frame header"));
        }
        let (long, px) = (width.max(height), px as usize);
        if long > max_edge as usize {
            return Err(Unfit("too large"));
        }
        let mut sampling = Vec::new();
        for c in s[6..].as_chunks::<3>().0 {
            let (h, v) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || c[2] > 3 {
                return Err(Unfit("sampling"));
            }
            // A single component is never interleaved, whatever its factors say.
            sampling.push(if n == 1 { (1, 1) } else { (h, v) });
        }
        self.other_colors |= n == 3 && [s[6], s[9], s[12]] == *b"RGB";
        let h_max = sampling.iter().map(|s| s.0).max().unwrap_or(1);
        let v_max = sampling.iter().map(|s| s.1).max().unwrap_or(1);
        if sampling[0] != (h_max, v_max) {
            return Err(Unfit("brightness stored smaller than color"));
        }
        // Half the color resolution would be lost at 1/4 if the file has only half of it.
        let full_color = sampling.iter().all(|s| *s == (h_max, v_max));
        let side = if long.div_ceil(8) >= px {
            1
        } else if long.div_ceil(4) >= px && full_color && !progressive {
            2
        } else {
            return Err(Unfit("too small"));
        };
        let comps = s[6..]
            .as_chunks::<3>()
            .0
            .iter()
            .zip(sampling)
            .map(|(c, (h, v))| {
                // Color planes at half the size come out as large as the brightness then.
                let side = match progressive {
                    false if h < h_max || v < v_max => 2,
                    _ => side,
                };
                let blocks = (
                    width.div_ceil(8 * h_max) * h,
                    height.div_ceil(8 * v_max) * v,
                );
                Component {
                    id: c[0],
                    h,
                    v,
                    quant: c[2].into(),
                    q: [0; 5],
                    used: (
                        (width * h).div_ceil(8 * h_max),
                        (height * v).div_ceil(8 * v_max),
                    ),
                    blocks,
                    side,
                    data: vec![0; blocks.0 * blocks.1 * side * side],
                    size: (
                        (width * h * side).div_ceil(8 * h_max),
                        (height * v * side).div_ceil(8 * v_max),
                    ),
                    done: false,
                }
            })
            .collect();
        self.frame = Some(Frame {
            width,
            height,
            progressive,
            side,
            comps,
        });
        Ok(())
    }

    /// Decode one scan. Scans that hold only detail (progressive files) are left unread.
    fn scan(&mut self, s: &[u8]) -> Result<()> {
        let frame = self.frame.as_mut().ok_or(Unfit("scan before frame"))?;
        let n = s.first().map_or(0, |n| usize::from(*n));
        if n == 0 || n > frame.comps.len() || s.len() != 4 + 2 * n {
            return Err(Unfit("scan header"));
        }
        let mut parts: Vec<ScanPart> = Vec::new();
        for c in s[1..=2 * n].as_chunks::<2>().0 {
            let comp = frame.comps.iter().position(|x| x.id == c[0]);
            let comp = comp.ok_or(Unfit("scan header"))?;
            let (dc, ac) = (usize::from(c[1] >> 4), usize::from(c[1] & 15));
            if dc > 3 || ac > 3 || parts.iter().any(|p| p.comp == comp) {
                return Err(Unfit("scan header"));
            }
            parts.push(ScanPart { comp, dc, ac });
        }
        if self.other_colors && frame.comps.len() == 3 {
            return Err(Unfit("not YCbCr"));
        }
        let (from, to) = (s[1 + 2 * n], s[2 + 2 * n]);
        let (high, low) = (s[3 + 2 * n] >> 4, s[3 + 2 * n] & 15);
        let pass = if !frame.progressive {
            Pass::Whole
        } else if from > 0 {
            return Ok(());
        } else if to > 0 || low > 13 {
            return Err(Unfit("scan header"));
        } else if high == 0 {
            Pass::First(low)
        } else {
            Pass::Refine(low)
        };
        for p in &parts {
            if let Some(t) = &mut self.dc[p.dc] {
                t.prepare_dc();
            }
            if let (Some(t), Pass::Whole) = (&mut self.ac[p.ac], pass) {
                t.prepare_ac();
            }
            let c = &mut frame.comps[p.comp];
            if c.done {
                return Err(Unfit("component sent twice"));
            }
            c.q = self.quant[c.quant];
            c.done = matches!(pass, Pass::Whole | Pass::First(0) | Pass::Refine(0));
        }
        self.blocks(&parts, pass)
    }

    fn blocks(&mut self, parts: &[ScanPart], pass: Pass) -> Result<()> {
        let frame = self.frame.as_mut().ok_or(Unfit("scan before frame"))?;
        let bits = &mut self.bits;
        // A scan of one component has one block per MCU and skips the padding blocks.
        let alone = parts.len() == 1;
        let first = &frame.comps[parts[0].comp];
        let (columns, rows) = if alone {
            first.used
        } else {
            (first.blocks.0 / first.h, first.blocks.1 / first.v)
        };
        let mut average = [0i32; 3];
        let (mut left, mut restarts) = (self.restart, 0);
        for y in 0..rows {
            for x in 0..columns {
                if self.restart > 0 {
                    if left == 0 {
                        if bits.end_of_scan()? != 0xd0 + restarts {
                            return Err(Unfit("restart marker"));
                        }
                        restarts = (restarts + 1) % 8;
                        average = [0; 3];
                        left = self.restart;
                    }
                    left -= 1;
                }
                for p in parts {
                    let c = &mut frame.comps[p.comp];
                    let (h, v) = if alone { (1, 1) } else { (c.h, c.v) };
                    let stride = c.stride();
                    for i in 0..h * v {
                        let (bx, by) = (x * h + i % h, y * v + i / h);
                        let at = by * c.side * stride + bx * c.side;
                        if let Pass::Refine(low) = pass {
                            c.data[at] |= (bits.bit()? as i16) << low;
                            continue;
                        }
                        let table = self.dc[p.dc].as_ref().ok_or(Unfit("no DC table"))?;
                        let sum = &mut average[p.comp];
                        *sum = sum.wrapping_add(bits.dc(table)?);
                        if let Pass::First(low) = pass {
                            c.data[at] = (*sum << low) as i16;
                            continue;
                        }
                        let table = self.ac[p.ac].as_ref().ok_or(Unfit("no AC table"))?;
                        if c.side == 1 {
                            bits.skip_ac(table, 1)?;
                            c.data[at] = *sum as i16;
                            continue;
                        }
                        // The 2×2 inverse transform of the block's lowest frequencies.
                        let [_, across, down, _, both] = bits.low_ac(table)?;
                        let dc = i32::from(*sum as i16) * c.q[0];
                        let (across, down) = (across * c.q[1], down * c.q[2]);
                        let both = both * c.q[4];
                        let (top, bottom) = (dc.wrapping_add(down), dc.wrapping_sub(down));
                        let (l, r) = (across.wrapping_add(both), across.wrapping_sub(both));
                        c.data[at] = level(top.wrapping_add(l));
                        c.data[at + 1] = level(top.wrapping_sub(l));
                        c.data[at + stride] = level(bottom.wrapping_add(r));
                        c.data[at + stride + 1] = level(bottom.wrapping_sub(r));
                    }
                }
            }
        }
        Ok(())
    }
}

/// How a scan codes the averages; the shift is the number of low bits still missing.
#[derive(Clone, Copy)]
enum Pass {
    /// Baseline: all frequencies of a block in one go.
    Whole,
    First(u8),
    Refine(u8),
}

/// A Huffman table with direct lookups for the common short codes.
struct Table {
    /// Per code length: the largest code, and what turns a code into an index of `symbols`.
    last: [i32; 17],
    offset: [i32; 17],
    symbols: Vec<u8>,
    /// By the next `DC_BITS` bits: code length and symbol, 0 for longer codes.
    dc: Vec<u16>,
    /// By the next `AC_BITS` bits, see [`Table::ac_entry`].
    ac: Vec<u32>,
}

/// One AC symbol: bits it takes (code and value), coefficients it covers, bits of the value.
struct Step {
    bits: u32,
    run: u32,
    size: u32,
    /// The rest of the block is zero.
    end: bool,
}

impl Step {
    fn new(symbol: u8, code_bits: u32) -> Option<Step> {
        let (zeros, size) = (u32::from(symbol >> 4), u32::from(symbol & 15));
        let (run, end) = match (zeros, size) {
            (0, 0) => (0, true),
            (15, 0) => (16, false),
            (_, 0) => return None,
            _ => (zeros + 1, false),
        };
        Some(Step {
            bits: code_bits + size,
            run,
            size,
            end,
        })
    }

    fn pack(&self) -> u32 {
        self.bits | self.run << 5 | self.size << 10 | u32::from(self.end) << 15
    }

    #[inline(always)]
    fn unpack(e: u32) -> Step {
        Step {
            bits: e & 31,
            run: e >> 5 & 31,
            size: e >> 10 & 15,
            end: e >> 15 & 1 != 0,
        }
    }
}

/// `run` of an AC entry without a complete code: past the end of any block.
const LONG: u32 = 0xff;

impl Table {
    fn new(counts: &[u8; 16], symbols: &[u8]) -> Result<Table> {
        let mut t = Table {
            last: [-1; 17],
            offset: [0; 17],
            symbols: symbols.to_vec(),
            dc: Vec::new(),
            ac: Vec::new(),
        };
        let (mut code, mut index) = (0, 0);
        for (len, n) in (1..).zip(counts.iter().map(|n| i32::from(*n))) {
            t.offset[len] = index - code;
            if n > 0 {
                t.last[len] = code + n - 1;
            }
            code += n;
            index += n;
            if code > 1 << len {
                return Err(Unfit("Huffman table"));
            }
            code <<= 1;
        }
        Ok(t)
    }

    /// Fill the lookup for averages, unless an earlier scan did.
    fn prepare_dc(&mut self) {
        if self.dc.is_empty() {
            let entry = |v: u32| match self.find(v << (16 - DC_BITS)) {
                Some((symbol, len)) if len <= DC_BITS => (len as u16) << 8 | u16::from(symbol),
                _ => 0,
            };
            self.dc = (0..1 << DC_BITS).map(entry).collect();
        }
    }

    /// Fill the lookup for the other frequencies, unless an earlier scan did.
    fn prepare_ac(&mut self) {
        if self.ac.is_empty() {
            self.ac = (0..1 << AC_BITS).map(|v| self.ac_entry(v)).collect();
        }
    }

    /// Symbol and code length at the start of these 16 bits.
    fn find(&self, bits: u32) -> Option<(u8, u32)> {
        (1..=16).find_map(|len| {
            let code = (bits >> (16 - len)) as i32;
            (code <= self.last[len as usize])
                .then(|| (code + self.offset[len as usize]) as usize)
                .and_then(|i| Some((*self.symbols.get(i)?, len)))
        })
    }

    /// Low half: the first symbol as a packed [`Step`]. High half: every symbol whose code
    /// is completely in `v`, as one step: bits (5), run (8), end (1).
    fn ac_entry(&self, v: u32) -> u32 {
        let (mut first, mut bits, mut run, mut end) = (0, 0, 0, false);
        while bits < AC_BITS && !end {
            let rest = (v << bits) & ((1 << AC_BITS) - 1);
            let step = self
                .find(rest << (16 - AC_BITS))
                .filter(|(_, len)| bits + len <= AC_BITS)
                .and_then(|(symbol, len)| Step::new(symbol, len));
            let Some(step) = step else { break };
            if first == 0 {
                first = step.pack();
            }
            bits += step.bits;
            run += step.run;
            end = step.end;
        }
        if first == 0 {
            run = LONG;
        }
        first | (bits | run << 5 | u32::from(end) << 13) << 16
    }
}

/// Reads the entropy-coded data bit by bit, without its stuffed zero bytes.
struct Bits<S> {
    src: S,
    /// Data read ahead, up to the next marker (then followed by padding).
    buf: Vec<u8>,
    pos: usize,
    /// The next `n` bits, from the top.
    acc: u64,
    n: u32,
    /// The last byte read was 0xff: the next one tells what it means.
    escaped: bool,
    marker: Option<u8>,
    /// Bytes in `buf` before the padding, once the marker was found.
    end: usize,
}

/// Zero bytes after the data, so the last bits can be read eight bytes at a time.
const PADDING: usize = 16;

impl<S: BufRead> Bits<S> {
    fn new(src: S) -> Self {
        Bits {
            src,
            buf: Vec::new(),
            pos: 0,
            acc: 0,
            n: 0,
            escaped: false,
            marker: None,
            end: 0,
        }
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<()> {
        self.src.read_exact(buf).map_err(|_| Unfit("truncated"))
    }

    fn header<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0; N];
        self.read(&mut b)?;
        Ok(b)
    }

    fn next_marker(&mut self) -> Result<u8> {
        let [mut b] = self.header()?;
        if b != 0xff {
            return Err(Unfit("marker expected"));
        }
        while b == 0xff {
            [b] = self.header()?;
        }
        Ok(b)
    }

    /// At least 56 bits in `acc`.
    #[inline(always)]
    fn refill(&mut self) -> Result<()> {
        let Some(b) = self.buf[self.pos..].first_chunk() else {
            return self.refill_slow();
        };
        self.acc |= u64::from_be_bytes(*b) >> self.n;
        let bytes = (63 - self.n) / 8;
        self.pos += bytes as usize;
        self.n += bytes * 8;
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn refill_slow(&mut self) -> Result<()> {
        while self.buf.len() - self.pos < 8 {
            if self.marker.is_some() {
                return Err(Unfit("scan too short"));
            }
            self.fill()?;
        }
        self.refill()
    }

    /// Drop what was used and append the source's next chunk.
    fn fill(&mut self) -> Result<()> {
        self.buf.drain(..self.pos);
        self.pos = 0;
        let chunk = self.src.fill_buf().map_err(|_| Unfit("read error"))?;
        if chunk.is_empty() {
            return Err(Unfit("truncated"));
        }
        let mut rest = chunk;
        while let Some(&b) = rest.first() {
            if self.escaped {
                rest = &rest[1..];
                match b {
                    0 => self.buf.push(0xff),
                    0xff => continue,
                    m => self.marker = Some(m),
                }
                self.escaped = false;
                if self.marker.is_some() {
                    break;
                }
            }
            let plain = memchr::memchr(0xff, rest).unwrap_or(rest.len());
            self.buf.extend_from_slice(&rest[..plain]);
            self.escaped = plain < rest.len();
            rest = rest.get(plain + 1..).unwrap_or_default();
        }
        let used = chunk.len() - rest.len();
        self.src.consume(used);
        if self.marker.is_some() {
            self.end = self.buf.len();
            self.buf.resize(self.end + PADDING, 0);
        }
        Ok(())
    }

    /// Go to the marker that ends the data. An error when more bits were used than there are.
    fn end_of_scan(&mut self) -> Result<u8> {
        while self.marker.is_none() {
            self.pos = self.buf.len();
            self.n = 0;
            self.fill()?;
        }
        if self.pos * 8 > self.end * 8 + self.n as usize {
            return Err(Unfit("scan too short"));
        }
        self.buf.clear();
        (self.pos, self.acc, self.n) = (0, 0, 0);
        self.marker.take().ok_or(Unfit("no marker"))
    }

    #[inline(always)]
    fn skip(&mut self, n: u32) {
        self.acc <<= n;
        self.n -= n;
    }

    fn bit(&mut self) -> Result<u32> {
        self.refill()?;
        let b = (self.acc >> 63) as u32;
        self.skip(1);
        Ok(b)
    }

    /// The signed value in the next `size` bits.
    #[inline(always)]
    fn value(&mut self, size: u32) -> i32 {
        if size == 0 {
            return 0;
        }
        let v = (self.acc >> (64 - size)) as i32;
        self.skip(size);
        if v < 1 << (size - 1) {
            v - (1 << size) + 1
        } else {
            v
        }
    }

    /// The difference to the previous block's average.
    #[inline(always)]
    fn dc(&mut self, t: &Table) -> Result<i32> {
        self.refill()?;
        let e = t.dc[(self.acc >> (64 - DC_BITS)) as usize];
        let (size, len) = match e {
            0 => self.long_code(t)?,
            _ => (e as u8, u32::from(e >> 8)),
        };
        if size > 15 {
            return Err(Unfit("DC size"));
        }
        self.skip(len);
        Ok(self.value(size.into()))
    }

    #[cold]
    #[inline(never)]
    fn long_code(&self, t: &Table) -> Result<(u8, u32)> {
        t.find((self.acc >> 48) as u32).ok_or(Unfit("Huffman code"))
    }

    /// The next AC symbol, whose entry is `e`.
    #[inline(always)]
    fn step(&self, t: &Table, e: u32) -> Result<Step> {
        if e & 0xffff != 0 {
            return Ok(Step::unpack(e));
        }
        let (symbol, len) = self.long_code(t)?;
        Step::new(symbol, len).ok_or(Unfit("AC symbol"))
    }

    /// Step over the block's coefficients from `k` on.
    #[inline(always)]
    fn skip_ac(&mut self, t: &Table, mut k: u32) -> Result<()> {
        while k < 64 {
            self.refill()?;
            let e = t.ac[(self.acc >> (64 - AC_BITS)) as usize];
            let next = k + (e >> 21 & 0xff);
            if next < 64 {
                self.skip(e >> 16 & 31);
                if e >> 29 != 0 {
                    return Ok(());
                }
                k = next;
                continue;
            }
            // The block may end between these symbols: take only the first one.
            let step = self.step(t, e)?;
            self.skip(step.bits);
            if step.end {
                return Ok(());
            }
            k += step.run;
        }
        if k > 64 {
            return Err(Unfit("block too long"));
        }
        Ok(())
    }

    /// The coefficients 1 to 4 in zigzag order (at their index); the rest is stepped over.
    #[inline(always)]
    fn low_ac(&mut self, t: &Table) -> Result<[i32; 5]> {
        let mut low = [0; 5];
        let mut k = 1;
        while k < 5 {
            self.refill()?;
            let e = t.ac[(self.acc >> (64 - AC_BITS)) as usize];
            let step = self.step(t, e)?;
            self.skip(step.bits - step.size);
            if step.end {
                return Ok(low);
            }
            let value = self.value(step.size);
            k += step.run;
            if let Some(c) = low.get_mut(k as usize - 1) {
                *c = value;
            }
        }
        self.skip_ac(t, k)?;
        Ok(low)
    }
}
