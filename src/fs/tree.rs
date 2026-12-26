//! Recursive listing of a folder for downloads that save file by file (the "save to
//! folder" and "separately" choices of the download menu): one JSON line per entry,
//! `{"path":"sub/a.jpg","dir":false,"size":123,"mtime":"2026-11-04T21:14:00Z"}`, folders
//! before their contents, in natural order.
//!
//! The rules are the zip's (`fs::zipstream`): the walk opens each folder relative to its
//! parent with `O_NOFOLLOW`, leaves out symlinks, devices and FIFOs, never shows internal
//! names, and dot-names only with `include_hidden`. `only` limits the top level to a
//! selection. [`usage`] adds a folder up with the same rules (folder sizes in listings);
//! [`walk`] is the walk itself, for other visitors (the name search, `web::search`).

use crate::fs::path::RelPath;
use crate::fs::sort::natural_cmp;
use crate::fs::volume::{Meta, VolumeRoot};
use crate::fs::zipstream::listed_name;
use rustix::fs::{AtFlags, Dir, DirEntry, FileType, Mode, OFlags, openat, statat};
use std::io::{self, Write};
use std::os::fd::OwnedFd;

pub struct TreeSpec {
    pub include_hidden: bool,
    /// Only these top-level names (a selection); None = everything.
    pub only: Option<Vec<String>>,
}

/// One entry a walk found.
pub struct Found<'a> {
    /// Relative to the walk's base: `sub/a.jpg`.
    pub path: &'a str,
    pub name: &'a str,
    pub dir: bool,
    pub meta: Meta,
}

/// What a walk's visitor wants next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Go,
    Stop,
}

/// What a visitor says to a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    Yes,
    /// Not interesting: the entry isn't looked up or reported (a folder is still entered).
    No,
    Stop,
}

/// Who a walk reports to.
pub trait Visitor {
    /// Every file and folder of a level by its name alone, in no particular order, before
    /// anything else is read about it: a search of 100,000 names looks up only its hits.
    fn wants(&mut self, _name: &str) -> Want {
        Want::Yes
    }

    fn found(&mut self, f: &Found) -> Step;
}

impl<F: FnMut(&Found) -> Step> Visitor for F {
    fn found(&mut self, f: &Found) -> Step {
        self(f)
    }
}

/// Walk `base` (a folder in `vol`) with the rules above, reporting every regular file and
/// folder `v` wants: folders before their contents, each level in natural order (so the
/// paths come in natural path order). A folder that can't be opened is left out with its
/// contents. Returns false when `v` stopped the walk. The tree listing and the name search
/// walk this way.
pub fn walk(
    vol: &VolumeRoot,
    base: &RelPath,
    include_hidden: bool,
    only: Option<&[String]>,
    v: &mut dyn Visitor,
) -> io::Result<bool> {
    let dirfd = vol.open_dir(base)?;
    visit(&dirfd, &mut String::new(), include_hidden, only, v)
}

/// The type of a directory entry: from the entry itself where the file system says it, so
/// most entries need no stat. None: gone again.
fn kind_of(dirfd: &OwnedFd, ent: &DirEntry) -> Option<FileType> {
    match ent.file_type() {
        FileType::Unknown => statat(dirfd, ent.file_name(), AtFlags::SYMLINK_NOFOLLOW)
            .ok()
            .map(|st| FileType::from_raw_mode(st.st_mode as _)),
        t => Some(t),
    }
}

fn open_sub(dirfd: &OwnedFd, name: impl rustix::path::Arg) -> rustix::io::Result<OwnedFd> {
    openat(
        dirfd,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
}

/// `path` is where `dirfd` is, with a trailing slash (empty at the base); it is the same
/// again afterwards.
fn visit(
    dirfd: &OwnedFd,
    path: &mut String,
    include_hidden: bool,
    only: Option<&[String]>,
    v: &mut dyn Visitor,
) -> io::Result<bool> {
    struct Child {
        name: String,
        dir: bool,
        wanted: bool,
    }
    let mut children = Vec::new();
    let mut dir = Dir::read_from(dirfd)?;
    while let Some(ent) = dir.read() {
        let ent = ent?;
        let Some(name) = listed_name(&ent, include_hidden, only) else {
            continue;
        };
        let is_dir = match kind_of(dirfd, &ent) {
            Some(FileType::Directory) => true,
            Some(FileType::RegularFile) => false,
            _ => continue,
        };
        let wanted = match v.wants(name) {
            Want::Yes => true,
            Want::No => false,
            Want::Stop => return Ok(false),
        };
        if wanted || is_dir {
            children.push(Child {
                name: name.to_string(),
                dir: is_dir,
                wanted,
            });
        }
    }
    drop(dir);
    children.sort_by(|a, b| natural_cmp(&a.name, &b.name));

    let base = path.len();
    for c in &children {
        path.truncate(base);
        path.push_str(&c.name);
        let sub = if c.dir {
            match open_sub(dirfd, c.name.as_str()) {
                Ok(fd) => Some(fd),
                Err(e) => {
                    tracing::warn!("tree: skipping folder {path}: {e}");
                    continue;
                }
            }
        } else {
            None
        };
        if c.wanted {
            let Ok(st) = statat(dirfd, c.name.as_str(), AtFlags::SYMLINK_NOFOLLOW) else {
                continue;
            };
            let found = Found {
                path,
                name: &c.name,
                dir: c.dir,
                meta: Meta::from_stat(&st),
            };
            if v.found(&found) == Step::Stop {
                return Ok(false);
            }
        }
        if let Some(sub) = sub {
            path.push('/');
            if !visit(&sub, path, include_hidden, None, v)? {
                return Ok(false);
            }
        }
    }
    path.truncate(base);
    Ok(true)
}

/// Write the listing of `base` (a folder in `vol`) to `out`. Returns the number of lines.
pub fn write_tree<W: Write>(
    vol: &VolumeRoot,
    base: &RelPath,
    spec: &TreeSpec,
    mut out: W,
) -> io::Result<u64> {
    let mut count = 0;
    let mut failed = None;
    walk(
        vol,
        base,
        spec.include_hidden,
        spec.only.as_deref(),
        &mut |f: &Found| match line(&mut out, f.path, f.dir, &f.meta) {
            Ok(()) => {
                count += 1;
                Step::Go
            }
            Err(e) => {
                failed = Some(e);
                Step::Stop
            }
        },
    )?;
    if let Some(e) = failed {
        return Err(e);
    }
    out.flush()?;
    Ok(count)
}

fn line<W: Write>(out: &mut W, path: &str, dir: bool, meta: &Meta) -> io::Result<()> {
    out.write_all(b"{\"path\":")?;
    serde_json::to_writer(&mut *out, path)?;
    let size = if dir { 0 } else { meta.size };
    write!(out, ",\"dir\":{dir},\"size\":{size},\"mtime\":")?;
    match jiff::Timestamp::from_second(meta.mtime) {
        Ok(t) => writeln!(out, "\"{t}\"}}"),
        Err(_) => out.write_all(b"null}\n"),
    }
}

/// What a folder holds, added up by [`usage`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct Usage {
    /// Sum of the files' sizes (what a download of the folder would be).
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    /// False when the walk stopped at `limits` (too many entries or out of time): then the
    /// folder holds at least this much.
    pub complete: bool,
}

/// Where [`usage`] stops, so a huge folder can't keep a request busy.
pub struct UsageLimits {
    pub max_entries: u64,
    pub deadline: std::time::Instant,
}

/// Add up the files under `base`, with the tree's walk rules (no symlinks, no internal
/// names, dot-names only with `include_hidden`). Unreadable subfolders are left out.
pub fn usage(
    vol: &VolumeRoot,
    base: &RelPath,
    include_hidden: bool,
    limits: &UsageLimits,
) -> io::Result<Usage> {
    let mut u = Usage::default();
    u.complete = add_up(&vol.open_dir(base)?, include_hidden, limits, &mut u)?;
    Ok(u)
}

/// Like `visit`, without names and order, which a sum doesn't need. False at the limits.
fn add_up(
    dirfd: &OwnedFd,
    include_hidden: bool,
    limits: &UsageLimits,
    u: &mut Usage,
) -> io::Result<bool> {
    let mut subs = Vec::new();
    let mut dir = Dir::read_from(dirfd)?;
    while let Some(ent) = dir.read() {
        let ent = ent?;
        if listed_name(&ent, include_hidden, None).is_none() {
            continue;
        }
        let kind = kind_of(dirfd, &ent);
        if !matches!(kind, Some(FileType::Directory | FileType::RegularFile)) {
            continue;
        }
        let seen = u.files + u.dirs;
        if seen >= limits.max_entries
            || (seen.is_multiple_of(256) && std::time::Instant::now() >= limits.deadline)
        {
            return Ok(false);
        }
        if kind == Some(FileType::Directory) {
            u.dirs += 1;
            subs.push(ent.file_name().to_owned());
        } else if let Ok(st) = statat(dirfd, ent.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
            u.files += 1;
            u.bytes += Meta::from_stat(&st).size;
        }
    }
    drop(dir);
    for name in subs {
        match open_sub(dirfd, name.as_c_str()) {
            Ok(sub) => {
                if !add_up(&sub, include_hidden, limits, u)? {
                    return Ok(false);
                }
            }
            Err(e) => {
                u.dirs -= 1;
                tracing::warn!("folder size: skipping {name:?}: {e}");
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn vol(root: &std::path::Path) -> VolumeRoot {
        let cfg = Config::from_toml_str(&format!(
            "[server]\npublic_url = \"http://x.org\"\n[volumes.T]\npath = \"{}\"\n",
            root.display()
        ))
        .unwrap();
        VolumeRoot::open(cfg.volumes["T"].clone()).unwrap()
    }

    fn lines(v: &VolumeRoot, spec: &TreeSpec) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        write_tree(v, &RelPath::default(), spec, &mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn lists_the_tree_like_the_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("Urlaub/Tag 10")).unwrap();
        std::fs::create_dir_all(root.join("Urlaub/Tag 2")).unwrap();
        std::fs::create_dir_all(root.join("leer")).unwrap();
        std::fs::create_dir_all(root.join(".chestcraft-trash/x")).unwrap();
        std::fs::write(root.join("Urlaub/Tag 2/a.jpg"), b"abc").unwrap();
        std::fs::write(root.join("Urlaub/.hidden"), b"h").unwrap();
        std::fs::write(root.join("b.txt"), b"hello").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("Urlaub/link")).unwrap();
        let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_793_826_840);
        std::fs::File::options()
            .write(true)
            .open(root.join("b.txt"))
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        let v = vol(root);

        let all = lines(
            &v,
            &TreeSpec {
                include_hidden: false,
                only: None,
            },
        );
        let paths: Vec<&str> = all.iter().map(|l| l["path"].as_str().unwrap()).collect();
        assert_eq!(
            paths,
            [
                "b.txt",
                "leer",
                "Urlaub",
                "Urlaub/Tag 2",
                "Urlaub/Tag 2/a.jpg",
                "Urlaub/Tag 10"
            ]
        );
        assert_eq!(
            all[0],
            serde_json::json!({"path": "b.txt", "dir": false, "size": 5,
                "mtime": "2026-11-04T21:14:00Z"})
        );
        assert_eq!(
            (all[1]["dir"].as_bool(), all[1]["size"].as_u64()),
            (Some(true), Some(0))
        );

        let hidden = lines(
            &v,
            &TreeSpec {
                include_hidden: true,
                only: Some(vec!["Urlaub".into()]),
            },
        );
        let paths: Vec<&str> = hidden.iter().map(|l| l["path"].as_str().unwrap()).collect();
        assert_eq!(
            paths,
            [
                "Urlaub",
                "Urlaub/.hidden",
                "Urlaub/Tag 2",
                "Urlaub/Tag 2/a.jpg",
                "Urlaub/Tag 10"
            ]
        );
    }

    #[test]
    fn usage_adds_up_like_the_tree() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join(".chestcraft-trash")).unwrap();
        std::fs::write(root.join("a/one"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("a/b/two"), vec![0u8; 20]).unwrap();
        std::fs::write(root.join("a/.dot"), vec![0u8; 3]).unwrap();
        std::fs::write(root.join(".chestcraft-trash/gone"), vec![0u8; 1000]).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", root.join("a/link")).unwrap();
        let v = vol(root);
        let far = UsageLimits {
            max_entries: 1000,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
        };
        let u = usage(&v, &RelPath::default(), false, &far).unwrap();
        assert_eq!(
            u,
            Usage {
                bytes: 120,
                files: 2,
                dirs: 2,
                complete: true
            }
        );
        let u = usage(&v, &RelPath::default(), true, &far).unwrap();
        assert_eq!((u.bytes, u.files), (123, 3));
        let a = RelPath::parse("a").unwrap();
        assert_eq!(usage(&v, &a, false, &far).unwrap().bytes, 120);
        let tight = UsageLimits {
            max_entries: 2,
            ..far
        };
        let u = usage(&v, &RelPath::default(), false, &tight).unwrap();
        assert!(!u.complete);
        assert!(u.files + u.dirs <= 2);
    }
}
