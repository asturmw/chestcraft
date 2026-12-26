//! Raster images: decode (format from the content, EXIF orientation applied), shrink to
//! the requested size, encode as JPEG, or as PNG when the picture has transparency.
//!
//! Photos are far larger than their thumbnails, so JPEG and PNG files are shrunk while they
//! are read ([`super::jpeg`], [`Shrink`]) and the full picture is never in memory. Files
//! these ways don't fit, and all other formats, are decoded completely first.

use super::shrink::{self, FilterType, Pixel, Shrink};
use super::{Result, Thumb, jpeg, unusable};
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, RgbImage, RgbaImage};
use jpeg_encoder::{ColorType, SamplingFactor};
use std::borrow::Cow;
use std::io::{BufRead, Cursor, Seek};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::{ScanlineReadStatus, ScanlineStatus};

/// How JPEG files begin.
const JPEG: &[u8] = b"\xff\xd8\xff";
const JPEG_QUALITY: u8 = 82;
/// Three times as fast as the default level 6, for files a tenth larger.
const PNG_LEVEL: CompressionType = CompressionType::Level(3);
/// Largest picture decoded (pixels on either edge).
const MAX_EDGE: u32 = 30_000;
/// Memory one decode may use.
const MAX_ALLOC: u64 = 1 << 30;

/// A small picture, not turned upright yet.
struct Small {
    /// `L8`, `Rgb8` or `Rgba8`.
    pixels: DynamicImage,
    /// `Rgb8` pixels are YCbCr, the way a JPEG stores them.
    ycbcr: bool,
    orientation: Orientation,
}

/// The thumbnail of an image file: at most `px` on the longest edge, never enlarged.
pub fn thumbnail(mut r: impl BufRead + Seek, px: u32) -> Result<Thumb> {
    let io = |e| unusable(format!("read: {e}"));
    let start = r.fill_buf().map_err(io)?;
    let small = if start.starts_with(JPEG) {
        photo(&mut r, px).or_else(|| {
            r.rewind().ok()?;
            jpeg_rows(&mut r, px)
        })
    } else if start.starts_with(b"\x89PNG") {
        png_rows(&mut r, px)
    } else {
        None
    };
    if let Some(small) = small {
        return small.encode();
    }
    r.rewind().map_err(io)?;
    let (img, orientation) = decode_unturned(r)?;
    shrink_decoded(img, px, orientation)?.encode()
}

/// A thumbnail from a larger one of the same file. None: that one isn't large enough to
/// hide that it was compressed before.
pub fn from_larger(larger: &[u8], px: u32) -> Option<Thumb> {
    let (w, h) = dimensions(Cursor::new(larger))?;
    (w.max(h) >= 2 * px)
        .then(|| thumbnail(Cursor::new(larger), px).ok())
        .flatten()
}

/// The thumbnail of an uncompressed picture from ffmpeg, a PPM file: `P6`, width and
/// height, 255 on a line each, then the RGB samples.
pub fn frame(mut ppm: Vec<u8>, px: u32) -> Result<Thumb> {
    let parse = || {
        let mut lines = ppm.splitn(4, |b| *b == b'\n');
        let magic = lines.next()?;
        let (w, h) = std::str::from_utf8(lines.next()?).ok()?.split_once(' ')?;
        let max = lines.next()?;
        let header = ppm.len() - lines.next()?.len();
        (magic == b"P6" && max == b"255").then_some((w.parse().ok()?, h.parse().ok()?, header))
    };
    let (w, h, header) = parse().ok_or_else(|| unusable("no PPM frame"))?;
    ppm.drain(..header);
    let img = RgbImage::from_raw(w, h, ppm).ok_or_else(|| unusable("frame cut off"))?;
    encode(img.into(), px)
}

/// Shrink to `px` on the longest edge (never enlarge) and encode.
pub fn encode(img: DynamicImage, px: u32) -> Result<Thumb> {
    shrink_decoded(img, px, Orientation::NoTransforms)?.encode()
}

/// A JPEG much larger than `px`, from its lowest frequencies.
fn photo(r: impl BufRead, px: u32) -> Option<Small> {
    // The samples are averages already: a sharp filter for what little is left to shrink.
    const SHARP: FilterType = FilterType::Lanczos3;
    let pic = jpeg::decode(r, px, MAX_EDGE)
        .inspect_err(|e| tracing::trace!("JPEG needs the complete decoder: {e:?}"))
        .ok()?;
    let (w, h) = shrink::fit(pic.full.0, pic.full.1, px);
    let [first, colors @ ..] = pic.planes.as_slice() else {
        return None;
    };
    let size = (first.width, first.height);
    // The picture's edge may cut the last samples: leave their padding out.
    let area = (
        f64::from(pic.full.0) * pic.scale,
        f64::from(pic.full.1) * pic.scale,
    );
    let (pixel, data) = if colors.is_empty() {
        (Pixel::Gray, Cow::Borrowed(&first.samples))
    } else {
        let mut mixed = vec![0; first.samples.len() * 3];
        for (i, plane) in pic.planes.iter().enumerate() {
            let from = (plane.width, plane.height);
            let samples = if from == size {
                Cow::Borrowed(&plane.samples)
            } else {
                let all = (f64::from(from.0), f64::from(from.1));
                let samples = &plane.samples;
                Cow::Owned(shrink::resize(
                    Pixel::Gray,
                    samples,
                    from,
                    all,
                    size,
                    SHARP,
                )?)
            };
            for (pixel, s) in mixed.as_chunks_mut::<3>().0.iter_mut().zip(samples.iter()) {
                pixel[i] = *s;
            }
        }
        (Pixel::Rgb, Cow::Owned(mixed))
    };
    let data = shrink::resize(pixel, &data, size, area, (w, h), SHARP)?;
    Some(Small {
        pixels: picture(pixel, w, h, data)?,
        ycbcr: !colors.is_empty(),
        orientation: orientation(pic.exif.as_deref()),
    })
}

fn orientation(exif: Option<&[u8]>) -> Orientation {
    exif.and_then(Orientation::from_exif_chunk)
        .unwrap_or(Orientation::NoTransforms)
}

fn jpeg_options() -> DecoderOptions {
    DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(MAX_EDGE as usize)
        .set_max_height(MAX_EDGE as usize)
}

/// Any JPEG larger than `px`, a few rows of pixels at a time. The decoder is much slower on
/// a buffered file than on bytes in memory, so the (compressed) file is read first.
fn jpeg_rows(r: &mut impl BufRead, px: u32) -> Option<Small> {
    let mut file = Vec::new();
    r.read_to_end(&mut file).ok()?;
    let mut d =
        zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(file.as_slice()), jpeg_options());
    d.decode_headers().ok()?;
    let (w, h) = d.dimensions()?;
    let src = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
    if src.0.max(src.1) <= px {
        return None;
    }
    let orientation = orientation(d.exif().map(Vec::as_slice));
    let (pixel, colors) = match d.input_colorspace()? {
        ColorSpace::Luma => (Pixel::Gray, ColorSpace::Luma),
        _ => (Pixel::Rgb, ColorSpace::RGB),
    };
    d.set_options(jpeg_options().jpeg_set_out_colorspace(colors));
    let mut rows = d.scanline_output();
    if rows.start().ok()? != ScanlineStatus::Ready {
        return None;
    }
    let mut shrink = Shrink::new(pixel, src, shrink::fit(src.0, src.1, px));
    let row = shrink.row_bytes();
    while !shrink.room().is_empty() {
        match rows.read_scanlines(shrink.room(), row).ok()? {
            ScanlineReadStatus::RowsProcessed { rows } if rows > 0 => shrink.filled(rows)?,
            // Cut off: the complete decoder shows what there is.
            _ => return None,
        }
    }
    shrunk(shrink, pixel, orientation)
}

/// A PNG larger than `px`, row by row.
fn png_rows(r: impl BufRead + Seek, px: u32) -> Option<Small> {
    let limits = png::Limits {
        bytes: MAX_ALLOC as usize,
    };
    let mut d = png::Decoder::new_with_limits(r, limits);
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut d = d.read_info().ok()?;
    let info = d.info();
    let src = info.size();
    let long = src.0.max(src.1);
    if info.interlaced || long <= px || long > MAX_EDGE {
        return None;
    }
    let orientation = orientation(info.exif_metadata.as_deref());
    let pixel = match d.output_color_type() {
        (png::ColorType::Grayscale, png::BitDepth::Eight) => Pixel::Gray,
        (png::ColorType::Rgb, png::BitDepth::Eight) => Pixel::Rgb,
        (png::ColorType::Rgba, png::BitDepth::Eight) => Pixel::Rgba,
        _ => return None,
    };
    let mut shrink = Shrink::new(pixel, src, shrink::fit(src.0, src.1, px));
    let row = shrink.row_bytes();
    while !shrink.room().is_empty() {
        d.read_row(&mut shrink.room()[..row]).ok()??;
        shrink.filled(1)?;
    }
    shrunk(shrink, pixel, orientation)
}

fn shrunk(shrink: Shrink, pixel: Pixel, orientation: Orientation) -> Option<Small> {
    let (w, h) = shrink.size();
    Some(Small {
        pixels: picture(pixel, w, h, shrink.finish()?)?,
        ycbcr: false,
        orientation,
    })
}

fn picture(pixel: Pixel, w: u32, h: u32, data: Vec<u8>) -> Option<DynamicImage> {
    Some(match pixel {
        Pixel::Gray => image::GrayImage::from_raw(w, h, data)?.into(),
        Pixel::Rgb => RgbImage::from_raw(w, h, data)?.into(),
        Pixel::Rgba => RgbaImage::from_raw(w, h, data)?.into(),
    })
}

fn decode_unturned(r: impl BufRead + Seek) -> Result<(DynamicImage, Orientation)> {
    let mut reader = ImageReader::new(r)
        .with_guessed_format()
        .map_err(|e| unusable(format!("read: {e}")))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_ALLOC);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| unusable(format!("format: {e}")))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let img = DynamicImage::from_decoder(decoder).map_err(|e| unusable(format!("decode: {e}")))?;
    Ok((img, orientation))
}

/// The complete picture, upright.
pub fn decode_bytes(bytes: &[u8]) -> Result<DynamicImage> {
    let (mut img, orientation) = decode_unturned(Cursor::new(bytes))?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// Width and height as shown (EXIF orientation applied), read from the file's header:
/// nothing is decoded. None when the content is no picture this build reads.
pub fn dimensions(mut r: impl BufRead + Seek) -> Option<(u32, u32)> {
    use Orientation::{Rotate90, Rotate90FlipH, Rotate270, Rotate270FlipH};
    let ((w, h), orientation) = if r.fill_buf().ok()?.starts_with(JPEG) {
        // `image` would read the whole file.
        let mut d = zune_jpeg::JpegDecoder::new_with_options(r, jpeg_options());
        d.decode_headers().ok()?;
        let (w, h) = d.dimensions()?;
        let size = (u32::try_from(w).ok()?, u32::try_from(h).ok()?);
        (size, orientation(d.exif().map(Vec::as_slice)))
    } else {
        let mut d = ImageReader::new(r)
            .with_guessed_format()
            .ok()?
            .into_decoder()
            .ok()?;
        (d.dimensions(), d.orientation().ok()?)
    };
    Some(match orientation {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => (h, w),
        _ => (w, h),
    })
}

fn shrink_decoded(img: DynamicImage, px: u32, orientation: Orientation) -> Result<Small> {
    let (w, h) = (img.width(), img.height());
    let size = shrink::fit(w, h, px);
    let pixel = match &img {
        DynamicImage::ImageLuma8(_) => Some(Pixel::Gray),
        DynamicImage::ImageRgb8(_) => Some(Pixel::Rgb),
        DynamicImage::ImageRgba8(_) => Some(Pixel::Rgba),
        _ => None,
    };
    let pixels = match pixel {
        Some(_) if size == (w, h) => img,
        Some(pixel) => shrink::shrink(pixel, img.as_bytes(), (w, h), size)
            .and_then(|data| picture(pixel, size.0, size.1, data))
            .ok_or_else(|| unusable("resize"))?,
        // More than 8 bits per sample.
        None => {
            let small = match size == (w, h) {
                true => img,
                false => img.thumbnail(px, px),
            };
            match small.color().has_alpha() {
                true => small.into_rgba8().into(),
                false => small.into_rgb8().into(),
            }
        }
    };
    Ok(Small {
        pixels,
        ycbcr: false,
        orientation,
    })
}

impl Small {
    fn encode(mut self) -> Result<Thumb> {
        self.pixels.apply_orientation(self.orientation);
        let (w, h) = (self.pixels.width(), self.pixels.height());
        match &self.pixels {
            DynamicImage::ImageLuma8(p) => to_jpeg(p, w, h, ColorType::Luma),
            DynamicImage::ImageRgb8(p) if self.ycbcr => to_jpeg(p, w, h, ColorType::Ycbcr),
            DynamicImage::ImageRgb8(p) => to_jpeg(p, w, h, ColorType::Rgb),
            // The JPEG encoder leaves the alpha channel out.
            DynamicImage::ImageRgba8(p) if p.pixels().all(|p| p.0[3] == 255) => {
                to_jpeg(p, w, h, ColorType::Rgba)
            }
            DynamicImage::ImageRgba8(p) => to_png(p),
            _ => Err(unusable("pixel format")),
        }
    }
}

fn to_jpeg(data: &[u8], w: u32, h: u32, colors: ColorType) -> Result<Thumb> {
    let edge = |e: u32| u16::try_from(e).map_err(|_| unusable("jpeg: too large"));
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, JPEG_QUALITY);
    // Full color resolution: thumbnails of drawings and screenshots keep crisp edges.
    encoder.set_sampling_factor(SamplingFactor::F_1_1);
    encoder
        .encode(data, edge(w)?, edge(h)?, colors)
        .map_err(|e| unusable(format!("jpeg: {e}")))?;
    Ok(Thumb {
        bytes: out,
        mime: "image/jpeg",
    })
}

fn to_png(img: &RgbaImage) -> Result<Thumb> {
    let mut out = Vec::new();
    img.write_with_encoder(PngEncoder::new_with_quality(
        &mut out,
        PNG_LEVEL,
        PngFilter::Adaptive,
    ))
    .map_err(|e| unusable(format!("png: {e}")))?;
    Ok(Thumb {
        bytes: out,
        mime: "image/png",
    })
}
