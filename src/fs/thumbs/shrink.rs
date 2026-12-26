//! Shrinking pictures: SIMD convolution (`fast_image_resize`), on a complete picture or on
//! one that arrives row by row. In the second case only a strip of the source is in memory.

use fast_image_resize as fir;
pub use fir::FilterType;
use fir::images::{TypedImage, TypedImageRef};
use fir::pixels::{U8, U8x3, U8x4};

/// 8-bit pixels by their channels.
#[derive(Clone, Copy)]
pub enum Pixel {
    Gray = 1,
    Rgb = 3,
    Rgba = 4,
}

impl Pixel {
    pub fn bytes(self) -> usize {
        self as usize
    }
}

/// For complete pictures and rows. Its curve is `SUPPORT` target pixels wide on either side.
const FILTER: FilterType = FilterType::CatmullRom;
const SUPPORT: f64 = 2.0;
/// Source rows kept in memory beyond what a single target row needs.
const STRIP: usize = 256;

/// Size of a `w` × `h` picture with the longest edge at `px`; it is never enlarged.
pub fn fit(w: u32, h: u32, px: u32) -> (u32, u32) {
    let long = w.max(h);
    if long <= px {
        return (w, h);
    }
    let ratio = f64::from(px) / f64::from(long);
    let edge = |e: u32| ((f64::from(e) * ratio).round() as u32).max(1);
    (edge(w), edge(h))
}

/// Takes a picture's rows from top to bottom and shrinks it on the way.
pub struct Shrink {
    pixel: Pixel,
    src: (usize, usize),
    dst: (usize, usize),
    /// Source rows from `first` on, `have` of them filled.
    strip: Vec<u8>,
    first: usize,
    have: usize,
    /// The target, `done` rows of it finished.
    out: Vec<u8>,
    done: usize,
    /// Source rows per target row.
    scale: f64,
    resizer: fir::Resizer,
}

impl Shrink {
    pub fn new(pixel: Pixel, src: (u32, u32), dst: (u32, u32)) -> Shrink {
        let size = |(w, h): (u32, u32)| (w as usize, h as usize);
        let scale = f64::from(src.1) / f64::from(dst.1);
        let window = 2.0 * SUPPORT * scale.max(1.0);
        let (src, dst) = (size(src), size(dst));
        let rows = src.1.min(window.ceil() as usize + 2 + STRIP);
        Shrink {
            pixel,
            src,
            dst,
            strip: vec![0; rows * src.0 * pixel.bytes()],
            first: 0,
            have: 0,
            out: vec![0; dst.0 * dst.1 * pixel.bytes()],
            done: 0,
            scale,
            resizer: fir::Resizer::new(),
        }
    }

    /// Size of the shrunk picture.
    pub fn size(&self) -> (u32, u32) {
        (self.dst.0 as u32, self.dst.1 as u32)
    }

    /// Bytes per source row.
    pub fn row_bytes(&self) -> usize {
        self.src.0 * self.pixel.bytes()
    }

    /// Room for the next rows (at least one), to be filled from its start. Empty once the
    /// picture is complete.
    pub fn room(&mut self) -> &mut [u8] {
        let row = self.row_bytes();
        let left = self.src.1 - self.first - self.have;
        let rest = &mut self.strip[self.have * row..];
        let len = rest.len().min(left * row);
        &mut rest[..len]
    }

    /// `rows` more rows were written to [`Self::room`]. None: the resizer failed.
    pub fn filled(&mut self, rows: usize) -> Option<()> {
        self.have += rows;
        let last = self.first + self.have == self.src.1;
        if !last && !self.room().is_empty() {
            return Some(());
        }
        // Target rows whose source rows are all here.
        let scale = self.scale;
        let support = SUPPORT * scale.max(1.0);
        let until = if last {
            self.dst.1
        } else {
            let center = (self.first + self.have) as f64 - support - 1.0;
            ((center / scale - 0.5) as usize + 1).clamp(self.done, self.dst.1)
        };
        let row = self.row_bytes();
        if until > self.done {
            let out_row = self.dst.0 * self.pixel.bytes();
            let top = self.done as f64 * scale - self.first as f64;
            let height = ((until - self.done) as f64 * scale).min(self.have as f64 - top);
            let options = options(FILTER).crop(0.0, top, self.src.0 as f64, height);
            convolve(
                &mut self.resizer,
                self.pixel,
                (&self.strip[..self.have * row], self.src.0, self.have),
                (
                    &mut self.out[self.done * out_row..until * out_row],
                    self.dst.0,
                    until - self.done,
                ),
                &options,
            )?;
            self.done = until;
        }
        let needed = (self.done as f64 + 0.5) * scale - support - 1.0;
        let drop = (needed as usize).saturating_sub(self.first).min(self.have);
        self.strip.copy_within(drop * row..self.have * row, 0);
        self.first += drop;
        self.have -= drop;
        Some(())
    }

    /// The shrunk picture, once all rows were given.
    pub fn finish(self) -> Option<Vec<u8>> {
        (self.done == self.dst.1).then_some(self.out)
    }
}

fn options(filter: FilterType) -> fir::ResizeOptions {
    fir::ResizeOptions::new().resize_alg(fir::ResizeAlg::Convolution(filter))
}

/// `from` and `to`: samples, width and height.
fn convolve(
    resizer: &mut fir::Resizer,
    pixel: Pixel,
    from: (&[u8], usize, usize),
    to: (&mut [u8], usize, usize),
    options: &fir::ResizeOptions,
) -> Option<()> {
    // Only these three of the crate's many pixel types end up in the binary.
    fn typed<P: fir::PixelTrait>(
        resizer: &mut fir::Resizer,
        (from, w, h): (&[u8], usize, usize),
        (to, to_w, to_h): (&mut [u8], usize, usize),
        options: &fir::ResizeOptions,
    ) -> Option<()> {
        let from = TypedImageRef::<P>::from_buffer(w as u32, h as u32, from).ok()?;
        let mut to = TypedImage::<P>::from_buffer(to_w as u32, to_h as u32, to).ok()?;
        resizer.resize_typed(&from, &mut to, options).ok()
    }
    match pixel {
        Pixel::Gray => typed::<U8>(resizer, from, to, options),
        Pixel::Rgb => typed::<U8x3>(resizer, from, to, options),
        Pixel::Rgba => typed::<U8x4>(resizer, from, to, options),
    }
}

/// Shrink a complete picture. Strip by strip too: that needs far less memory than the
/// resizer's own buffers for all of it.
pub fn shrink(pixel: Pixel, data: &[u8], src: (u32, u32), dst: (u32, u32)) -> Option<Vec<u8>> {
    let mut s = Shrink::new(pixel, src, dst);
    let mut rest = data;
    while !s.room().is_empty() {
        let room = s.room();
        let (rows, after) = rest.split_at_checked(room.len())?;
        room.copy_from_slice(rows);
        rest = after;
        s.filled(rows.len() / s.row_bytes())?;
    }
    s.finish()
}

/// Resize the part `area` (from the top left corner) of a small picture.
pub fn resize(
    pixel: Pixel,
    data: &[u8],
    src: (u32, u32),
    area: (f64, f64),
    dst: (u32, u32),
    filter: FilterType,
) -> Option<Vec<u8>> {
    let (w, h) = (dst.0 as usize, dst.1 as usize);
    let mut out = vec![0; w * h * pixel.bytes()];
    convolve(
        &mut fir::Resizer::new(),
        pixel,
        (data, src.0 as usize, src.1 as usize),
        (&mut out, w, h),
        &options(filter).crop(0.0, 0.0, area.0, area.1),
    )?;
    Some(out)
}
