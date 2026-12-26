//! Embeds every file under `assets/` into the binary (served at /.cc/assets/): the file, a
//! hash of its contents (the version in its URL) and, for text, a gzip copy. Both are made
//! here, so the server neither compresses nor reads the files before someone asks.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::{env, fs};

fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let hidden = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with('.'));
        if hidden {
            continue;
        }
        if path.is_dir() {
            walk(base, &path, out);
        } else {
            out.push(path.strip_prefix(base).unwrap().to_path_buf());
        }
    }
}

fn main() {
    let root = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    println!("cargo:rerun-if-changed=assets");
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    // By the name in the URL: the server finds a file by binary search.
    files.sort_by_key(|f| f.to_string_lossy().replace('\\', "/"));
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let mut code = String::from("static ASSETS: &[Asset] = &[\n");
    for (i, rel) in files.iter().enumerate() {
        let key = rel.to_string_lossy().replace('\\', "/");
        let abs = root.join(rel);
        let bytes = fs::read(&abs).unwrap();
        let gzip = match gzip(rel, &bytes) {
            Some(packed) => {
                let file = out.join(format!("{i}.gz"));
                fs::write(&file, packed).unwrap();
                format!("Some(include_bytes!({:?}))", file.to_string_lossy())
            }
            None => "None".into(),
        };
        code.push_str(&format!(
            "    Asset {{ name: {key:?}, hash: \"{:016x}\", bytes: include_bytes!({:?}), gzip: {gzip} }},\n",
            fnv1a(&bytes),
            abs.to_string_lossy()
        ));
    }
    code.push_str("];\n");
    fs::write(out.join("assets.rs"), code).unwrap();
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in data {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A smaller copy of a text file; None for pictures and fonts, which are compressed.
fn gzip(rel: &Path, bytes: &[u8]) -> Option<Vec<u8>> {
    let text = ["css", "js", "svg", "json", "txt", "webmanifest"];
    if !text.contains(&rel.extension()?.to_str()?) {
        return None;
    }
    let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    z.write_all(bytes).unwrap();
    let packed = z.finish().unwrap();
    (packed.len() < bytes.len() * 9 / 10).then_some(packed)
}
