//! The shrinking decoders against the plain way: decode everything, average, encode.

use super::super::raster::{decode_bytes, dimensions, frame, thumbnail};
use super::super::shrink::{self, Pixel, Shrink};
use super::super::{Cache, Lookup, READ_AHEAD, Size, ThumbSource, jpeg, key};
use super::{encode, exif_orientation, setup};
use crate::fs::thumbs::{GRID_PX, VIEW_PX};
use crate::fs::volume::VolumeRoot;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GrayImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};

/// The thumbnail as it was made before anything was shrunk while reading.
fn plain(bytes: &[u8], px: u32) -> Vec<u8> {
    let img = decode_bytes(bytes).unwrap();
    let img = match img.width().max(img.height()) > px {
        true => img.thumbnail(px, px),
        false => img,
    };
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 82)
        .encode_image(&img.to_rgb8())
        .unwrap();
    out
}

fn new(bytes: &[u8], px: u32) -> Vec<u8> {
    thumbnail(Cursor::new(bytes), px).unwrap().bytes
}

/// Mean absolute difference per channel.
fn difference(a: &[u8], b: &[u8]) -> f64 {
    let [a, b] = [a, b].map(|x| image::load_from_memory(x).unwrap().to_rgb8());
    assert_eq!(a.dimensions(), b.dimensions());
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(a, b)| u64::from(a.abs_diff(*b)))
        .sum();
    sum as f64 / a.len() as f64
}

/// Something like a photo: soft light, a few hard edges, fine grain; no two corners alike.
fn scene(w: u32, h: u32) -> RgbImage {
    let mut grain = 7u32;
    RgbImage::from_fn(w, h, |x, y| {
        let (u, v) = (x as f32 / w as f32, y as f32 / h as f32);
        grain = grain.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let light = 90.0 + 70.0 * (u * 5.0).sin() * (v * 4.0).cos() + (grain >> 28) as f32;
        let disc = (u - 0.3).hypot(v - 0.4) < 0.2;
        let c = match (disc, u + v > 1.5) {
            (true, _) => [light * 1.3, light * 0.6, 60.0],
            (_, true) => [light * 0.4, light * 0.8, light * 1.2],
            _ => [light, light * 0.9 + 20.0 * v, light * 0.7 + 60.0 * u],
        };
        Rgb(c.map(|c| c.clamp(0.0, 255.0) as u8))
    })
}

fn jpeg_file(img: &RgbImage, set: impl FnOnce(&mut Encoder<&mut Vec<u8>>)) -> Vec<u8> {
    let mut out = Vec::new();
    let mut e = Encoder::new(&mut out, 90);
    set(&mut e);
    let (w, h) = (img.width() as u16, img.height() as u16);
    e.encode(img, w, h, ColorType::Rgb).unwrap();
    out
}

type Setting = fn(&mut Encoder<&mut Vec<u8>>);

const VARIANTS: [(&str, Setting); 9] = [
    ("4:4:4", |e| e.set_sampling_factor(SamplingFactor::R_4_4_4)),
    ("4:2:0", |e| e.set_sampling_factor(SamplingFactor::R_4_2_0)),
    ("4:2:2", |e| e.set_sampling_factor(SamplingFactor::R_4_2_2)),
    ("4:4:0", |e| e.set_sampling_factor(SamplingFactor::R_4_4_0)),
    ("4:1:1, one scan per component", |e| {
        e.set_sampling_factor(SamplingFactor::R_4_1_1);
    }),
    ("restarts", |e| e.set_restart_interval(5)),
    ("optimized", |e| e.set_optimized_huffman_tables(true)),
    ("progressive", |e| e.set_progressive(true)),
    ("progressive with restarts", |e| {
        e.set_progressive(true);
        e.set_restart_interval(7);
        e.set_sampling_factor(SamplingFactor::R_4_2_0);
    }),
];

#[test]
fn jpegs_look_like_the_plain_way() {
    // Odd sizes: the last blocks are cut. 1/8, 1/4 and row by row.
    let img = scene(1003, 645);
    for (name, set) in VARIANTS {
        let file = jpeg_file(&img, set);
        for px in [120, 240, 400] {
            let d = difference(&plain(&file, px), &new(&file, px));
            assert!(d < 1.6, "{name} at {px}: {d}");
        }
    }
    let gray = DynamicImage::ImageRgb8(img).to_luma8();
    let file = encode(gray.into(), ImageFormat::Jpeg);
    for px in [120, 240, 400] {
        let d = difference(&plain(&file, px), &new(&file, px));
        assert!(d < 1.6, "gray at {px}: {d}");
    }
}

#[test]
fn low_frequencies_are_the_averages_of_the_blocks() {
    let img = DynamicImage::ImageRgb8(scene(808, 416)).to_luma8();
    let average = |full: &GrayImage, x: u32, y: u32, n: u32| {
        let block = (0..n * n).map(|i| full.get_pixel(x * n + i % n, y * n + i / n).0[0]);
        block.map(f64::from).sum::<f64>() / f64::from(n * n)
    };
    for (name, set) in VARIANTS {
        let file = jpeg_file(&DynamicImage::ImageLuma8(img.clone()).to_rgb8(), set);
        let full = decode_bytes(&file).unwrap().to_luma8();
        for (px, n, most) in [(101, 8, 1.0), (202, 4, 9.0)] {
            // 1/4 only for files where it loses no color.
            let Ok(pic) = jpeg::decode(&file[..], px, 5000) else {
                assert!(
                    n == 4 && !matches!(name, "4:4:4" | "optimized" | "restarts"),
                    "{name}"
                );
                continue;
            };
            let p = &pic.planes[0];
            assert_eq!((p.width, p.height), (808 / n, 416 / n), "{name}");
            for (i, s) in p.samples.iter().enumerate() {
                let (x, y) = (i as u32 % p.width, i as u32 / p.width);
                let d = (average(&full, x, y, n) - f64::from(*s)).abs();
                assert!(d <= most, "{name} 1/{n} at {x},{y}: off by {d}");
            }
        }
    }
}

#[test]
fn every_orientation_ends_upright() {
    let file = jpeg_file(&scene(900, 500), |_| {});
    for orientation in 1..=8 {
        let turned = exif_orientation(&file, orientation);
        let shown = dimensions(Cursor::new(&turned)).unwrap();
        assert_eq!(shown.0 > shown.1, orientation < 5);
        for px in [110, 400, 2000] {
            let d = difference(&plain(&turned, px), &new(&turned, px));
            assert!(d < 1.6, "orientation {orientation} at {px}: {d}");
        }
    }
}

#[test]
fn unusual_and_damaged_jpegs_keep_their_thumbnail() {
    let img = scene(700, 300);
    let mut cmyk = Vec::new();
    let ink: Vec<u8> = img
        .pixels()
        .flat_map(|p| [p.0[0], p.0[1], p.0[2], 200])
        .collect();
    Encoder::new(&mut cmyk, 90)
        .encode(&ink, 700, 300, ColorType::Cmyk)
        .unwrap();
    assert!(difference(&plain(&cmyk, 80), &new(&cmyk, 80)) < 1.6);

    // Cut off: the part that is there, as before.
    let mut file = jpeg_file(&img, |_| {});
    let cut = &file[..file.len() * 2 / 3];
    for px in [80, 300] {
        assert!(difference(&plain(cut, px), &new(cut, px)) < 1.6, "{px}");
    }

    // Any broken byte: an answer without a panic, and a thumbnail if there was one before.
    let start = file.len() / 50;
    for i in 0..24 {
        let at = start + i * (file.len() - start) / 24;
        let good = std::mem::replace(&mut file[at], [0, 0xff, 0x5a][i % 3]);
        for px in [80, 300] {
            let before = decode_bytes(&file).is_ok();
            assert_eq!(thumbnail(Cursor::new(&file), px).is_ok(), before, "{at}");
        }
        file[at] = good;
    }
}

#[test]
fn pngs_look_like_the_plain_way() {
    let img = scene(1003, 645);
    let dynamic = DynamicImage::ImageRgb8(img.clone());
    let opaque = [
        ("rgb", dynamic.clone()),
        ("rgba", dynamic.to_rgba8().into()),
        ("gray", dynamic.to_luma8().into()),
        ("16 bit", dynamic.to_rgb16().into()),
    ];
    for (name, img) in opaque {
        let file = encode(img, ImageFormat::Png);
        for px in [120, 400] {
            let d = difference(&plain(&file, px), &new(&file, px));
            assert!(d < 1.6, "{name} at {px}: {d}");
        }
    }

    // Transparent on the left, a soft edge in the middle.
    let alpha = RgbaImage::from_fn(1000, 500, |x, y| {
        let [r, g, b] = img.get_pixel(x, y).0;
        Rgba([r, g, b, (x.saturating_sub(400) * 2).min(255) as u8])
    });
    let old = image::imageops::thumbnail(&alpha, 100, 50);
    for img in [
        DynamicImage::ImageRgba8(alpha.clone()),
        DynamicImage::ImageRgba8(alpha).to_luma_alpha8().into(),
    ] {
        let color = img.color().has_color();
        let t = thumbnail(Cursor::new(encode(img, ImageFormat::Png)), 100).unwrap();
        assert_eq!(t.mime, "image/png");
        let new = image::load_from_memory(&t.bytes).unwrap().to_rgba8();
        for (a, b) in old.pixels().zip(new.pixels()) {
            assert!(a.0[3].abs_diff(b.0[3]) < 6, "{a:?} {b:?}");
            if color && a.0[3] == 255 {
                assert!((0..3).all(|i| a.0[i].abs_diff(b.0[i]) < 40), "{a:?} {b:?}");
            }
        }
    }
}

#[test]
fn frames_from_ffmpeg() {
    let img = scene(401, 203);
    let ppm = [b"P6\n401 203\n255\n", img.as_raw().as_slice()].concat();
    let t = frame(ppm.clone(), 100).unwrap();
    let png = encode(img.into(), ImageFormat::Png);
    assert!(difference(&plain(&png, 100), &t.bytes) < 1.6);
    for bad in [&ppm[..ppm.len() - 1], &ppm[1..], b"P6\n401 203\n255", b""] {
        assert!(frame(bad.to_vec(), 100).is_err());
    }
}

#[test]
fn shrinking_by_rows_is_shrinking() {
    for (w, h, px) in [
        (300, 2000, 64),
        (700, 31, 100),
        (90, 5000, 4999),
        (5, 900, 7),
    ] {
        let img = scene(w, h);
        let dst = shrink::fit(w, h, px);
        let whole = shrink::shrink(Pixel::Rgb, &img, (w, h), dst).unwrap();
        for step in [1, 13, usize::MAX] {
            let mut s = Shrink::new(Pixel::Rgb, (w, h), dst);
            let (row, mut at) = (s.row_bytes(), 0);
            while !s.room().is_empty() {
                let room = s.room();
                let n = room.len().min(row.saturating_mul(step));
                room[..n].copy_from_slice(&img.as_raw()[at..at + n]);
                at += n;
                s.filled(n / row).unwrap();
            }
            let rows = s.finish().unwrap();
            let most = rows.iter().zip(&whole).map(|(a, b)| a.abs_diff(*b)).max();
            assert!(most <= Some(2), "{w}x{h} by {step}: {most:?}");
        }
    }
}

#[tokio::test]
async fn grid_thumbnails_come_from_a_cached_view() {
    let t = setup();
    let p = t.file(
        "photo.jpg",
        &encode(RgbImage::new(3000, 100).into(), ImageFormat::Jpeg),
    );
    let fd = std::fs::File::open(&p).unwrap().into();
    let meta = VolumeRoot::meta(&fd).unwrap();
    let red = |w| {
        encode(
            RgbImage::from_pixel(w, 100, Rgb([250, 0, 0])).into(),
            ImageFormat::Jpeg,
        )
    };
    let view = key(&meta, ThumbSource::Image, Size::View);
    let grid = key(&meta, ThumbSource::Image, Size::Grid);
    let is_red = async |cache: &Cache| match cache.lookup(grid).await {
        Lookup::Hit(t) => image::load_from_memory(&t.bytes).unwrap().to_rgb8()[(2, 2)].0[0] > 200,
        _ => panic!("not cached"),
    };
    // Too small to hide what its own compression did: the file is read.
    t.thumbs.cache.store(view, red(500)).await;
    t.thumb(&p, Size::Grid).await.unwrap().unwrap();
    assert!(!is_red(&t.thumbs.cache).await);

    std::fs::remove_dir_all(t.tmp.path().join("cache")).unwrap();
    t.thumbs.cache.store(view, red(2048)).await;
    t.thumb(&p, Size::Grid).await.unwrap().unwrap();
    assert!(is_red(&t.thumbs.cache).await);
}

/// CPU time of this thread in ms.
fn cpu_ms() -> f64 {
    let s = std::fs::read_to_string("/proc/thread-self/schedstat").unwrap();
    s.split(' ').next().unwrap().parse::<f64>().unwrap() / 1e6
}

fn status_mb(key: &str) -> f64 {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = s.lines().find(|l| l.starts_with(key)).unwrap();
    line.split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<f64>()
        .unwrap()
        / 1024.0
}

/// CPU time (best of nine) and peak memory of both ways for the files in `$THUMB_BENCH`.
/// The fixed threshold makes the C library give large buffers back at once:
/// `MALLOC_MMAP_THRESHOLD_=65536 THUMB_BENCH="a.jpg b.png" cargo test --release --lib \
/// thumbs::tests::raster::bench -- --ignored --nocapture`
#[test]
#[ignore = "a benchmark, needs THUMB_BENCH"]
fn bench() {
    let measure = |f: &dyn Fn() -> Vec<u8>| {
        let mut times: Vec<f64> = (0..9)
            .map(|_| {
                let t = cpu_ms();
                std::hint::black_box(f());
                cpu_ms() - t
            })
            .collect();
        times.sort_by(f64::total_cmp);
        std::fs::write("/proc/self/clear_refs", "5").unwrap();
        let before = status_mb("VmRSS");
        let out = f();
        (times[0], status_mb("VmHWM") - before, out)
    };
    println!(
        "picture                      px |  ms before   after | MB before  after | KB before  after | difference"
    );
    for path in std::env::var("THUMB_BENCH").unwrap().split_whitespace() {
        let name = path.rsplit('/').next().unwrap();
        for px in [GRID_PX, VIEW_PX] {
            let (t0, m0, old) = measure(&|| plain(&std::fs::read(path).unwrap(), px));
            let (t1, m1, new) = measure(&|| {
                let f = std::fs::File::open(path).unwrap();
                let r = std::io::BufReader::with_capacity(READ_AHEAD, f);
                thumbnail(r, px).unwrap().bytes
            });
            println!(
                "{name:<26} {px:>4} | {t0:>9.1} {t1:>7.1} | {m0:>9.1} {m1:>6.1} | {:>9} {:>6} | {:.2}",
                old.len() / 1024,
                new.len() / 1024,
                difference(&old, &new)
            );
        }
    }
}

/// Damaged files through the whole path, for `FUZZ_SECS` seconds on all cores: nothing may
/// panic (or worse), whatever comes out. By hand, after an update of a decoder crate:
/// `FUZZ_SECS=60 cargo test --release --lib thumbs::tests::raster::fuzz -- --ignored`
#[test]
#[ignore = "runs as long as you tell it to"]
fn fuzz() {
    let secs = std::env::var("FUZZ_SECS").map_or(10, |s| s.parse().unwrap());
    let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let img = scene(700, 520);
    let mut seeds: Vec<Vec<u8>> = Vec::new();
    for sampling in [
        SamplingFactor::F_1_1,
        SamplingFactor::F_2_1,
        SamplingFactor::F_1_2,
        SamplingFactor::F_2_2,
    ] {
        for progressive in [false, true] {
            seeds.push(jpeg_file(&img, |e| {
                e.set_sampling_factor(sampling);
                e.set_progressive(progressive);
                if !progressive {
                    e.set_restart_interval(7);
                }
            }));
        }
    }
    for picture in [
        DynamicImage::from(img.clone()),
        DynamicImage::from(img).to_rgba8().into(),
    ] {
        let mut png = Cursor::new(Vec::new());
        picture.write_to(&mut png, ImageFormat::Png).unwrap();
        seeds.push(png.into_inner());
    }
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get()) as u64;
    let (tried, shown) = (&AtomicU64::new(0), &AtomicU64::new(0));
    let seeds = &seeds;
    std::thread::scope(|s| {
        for t in 0..cores {
            s.spawn(move || {
                let mut x = 0x9e37_79b9_7f4a_7c15 ^ (t + 1);
                let mut rnd = move |n: usize| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x % n as u64) as usize
                };
                while std::time::Instant::now() < end {
                    let mut file = seeds[rnd(seeds.len())].clone();
                    // Headers matter most: half of the changes go there.
                    for _ in 0..1 + rnd(6) {
                        let reach = if rnd(2) == 0 { 700 } else { file.len() };
                        let at = rnd(reach.min(file.len()));
                        file[at] = [rnd(256) as u8, 0xff, 0, file[at] ^ (1 << rnd(8))][rnd(4)];
                    }
                    if rnd(4) == 0 {
                        file.truncate(1 + rnd(file.len()));
                    }
                    let px = [16, 60, 120, 480][rnd(4)];
                    shown.fetch_add(
                        thumbnail(Cursor::new(&file), px).is_ok().into(),
                        Ordering::Relaxed,
                    );
                    let _ = dimensions(Cursor::new(&file));
                    tried.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    eprintln!("{tried:?} files, {shown:?} with a thumbnail");
}
