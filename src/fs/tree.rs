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
use std::time::Instant;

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

impl Usage {
    /// Add what a subfolder holds.
    fn add(&mut self, sub: &Usage) {
        self.bytes += sub.bytes;
        self.files += sub.files;
        self.dirs += sub.dirs;
        self.complete &= sub.complete;
    }
}

/// Where [`usage`] stops, so a huge folder can't keep a request busy.
pub struct UsageLimits<'a> {
    pub max_entries: u64,
    pub deadline: Instant,
    /// Asked now and then: does nobody wait for the answer any more?
    pub stop: &'a dyn Fn() -> bool,
}

/// What [`usage`] remembers about folders it met, so a folder's sum and the sums of its
/// subfolders cost one walk together. Times are when the oldest part was read.
pub trait Subtotals {
    fn known(&self, folder: &Meta) -> Option<(Instant, Usage)>;
    /// `depth`: levels below the folder that was asked for.
    fn keep(&self, folder: &Meta, depth: u32, read: Instant, sum: Usage);
}

/// Add up the files under `base`, with the tree's walk rules (no symlinks, no internal
/// names, dot-names only with `include_hidden`). Unreadable subfolders are left out.
pub fn usage(
    vol: &VolumeRoot,
    base: &RelPath,
    include_hidden: bool,
    limits: &UsageLimits,
    memo: &dyn Subtotals,
) -> io::Result<Usage> {
    let mut sum = Sum {
        include_hidden,
        limits,
        memo,
        seen: 0,
        read: Instant::now(),
    };
    sum.folder(&vol.open_dir(base)?, 0)
}

/// Like `visit`, without names and order, which a sum doesn't need.
struct Sum<'a> {
    include_hidden: bool,
    limits: &'a UsageLimits<'a>,
    memo: &'a dyn Subtotals,
    seen: u64,
    /// When the oldest part of the current folder's sum was read.
    read: Instant,
}

impl Sum<'_> {
    fn folder(&mut self, dirfd: &OwnedFd, depth: u32) -> io::Result<Usage> {
        // Taken before reading: a change meanwhile gives the folder another ctime.
        let meta = VolumeRoot::meta(dirfd)?;
        if let Some((read, known)) = self.memo.known(&meta) {
            self.read = self.read.min(read);
            return Ok(known);
        }
        let outer = std::mem::replace(&mut self.read, Instant::now());
        let u = self.read_folder(dirfd, depth)?;
        if u.complete {
            self.memo.keep(&meta, depth, self.read, u);
        }
        self.read = self.read.min(outer);
        Ok(u)
    }

    fn read_folder(&mut self, dirfd: &OwnedFd, depth: u32) -> io::Result<Usage> {
        let mut u = Usage {
            complete: true,
            ..Usage::default()
        };
        let mut subs = Vec::new();
        let mut dir = Dir::read_from(dirfd)?;
        while let Some(ent) = dir.read() {
            let ent = ent?;
            if listed_name(&ent, self.include_hidden, None).is_none() {
                continue;
            }
            let kind = kind_of(dirfd, &ent);
            if !matches!(kind, Some(FileType::Directory | FileType::RegularFile)) {
                continue;
            }
            if self.seen >= self.limits.max_entries
                || (self.seen.is_multiple_of(256)
                    && (Instant::now() >= self.limits.deadline || (self.limits.stop)()))
            {
                u.complete = false;
                return Ok(u);
            }
            self.seen += 1;
            if kind == Some(FileType::Directory) {
                subs.push(ent.file_name().to_owned());
            } else if let Ok(st) = statat(dirfd, ent.file_name(), AtFlags::SYMLINK_NOFOLLOW) {
                u.files += 1;
                u.bytes += Meta::from_stat(&st).size;
            }
        }
        drop(dir);
        for name in subs {
            let sub = match open_sub(dirfd, name.as_c_str()) {
                Ok(sub) => sub,
                Err(e) => {
                    tracing::warn!("folder size: skipping {name:?}: {e}");
                    continue;
                }
            };
            u.dirs += 1;
            u.add(&self.folder(&sub, depth + 1)?);
            if !u.complete {
                break;
            }
        }
        Ok(u)
    }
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

    struct Forgetful;
    impl Subtotals for Forgetful {
        fn known(&self, _: &Meta) -> Option<(Instant, Usage)> {
            None
        }
        fn keep(&self, _: &Meta, _: u32, _: Instant, _: Usage) {}
    }

    /// Sums of subfolders are kept with the time their oldest part was read, and used.
    #[test]
    fn usage_builds_on_what_is_known() {
        use std::cell::RefCell;
        use std::collections::HashMap;
        #[derive(Default)]
        struct Memo(RefCell<HashMap<u64, (u32, Instant, Usage)>>);
        impl Subtotals for Memo {
            fn known(&self, m: &Meta) -> Option<(Instant, Usage)> {
                self.0.borrow().get(&m.ino).map(|(_, at, u)| (*at, *u))
            }
            fn keep(&self, m: &Meta, depth: u32, at: Instant, u: Usage) {
                self.0.borrow_mut().insert(m.ino, (depth, at, u));
            }
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("c")).unwrap();
        std::fs::write(root.join("a/one"), vec![0u8; 100]).unwrap();
        std::fs::write(root.join("a/b/two"), vec![0u8; 20]).unwrap();
        std::fs::write(root.join("c/three"), vec![0u8; 5]).unwrap();
        let v = vol(root);
        let memo = Memo::default();
        let far = UsageLimits {
            max_entries: 1000,
            deadline: Instant::now() + std::time::Duration::from_secs(60),
            stop: &|| false,
        };
        let sum = |rel: &str| usage(&v, &RelPath::parse(rel).unwrap(), false, &far, &memo).unwrap();
        assert_eq!(sum("a").bytes, 120);
        let ino = |rel: &str| v.stat(&RelPath::parse(rel).unwrap()).unwrap().ino;
        let (depth, first, _) = memo.0.borrow()[&ino("a/b")];
        assert_eq!(depth, 1);

        // The whole: "a" isn't read again (it would hold more), "c" is.
        std::fs::write(root.join("a/b/late"), vec![0u8; 1000]).unwrap();
        let all = usage(&v, &RelPath::default(), false, &far, &memo).unwrap();
        assert_eq!((all.bytes, all.files, all.dirs), (125, 3, 3));
        let kept = memo.0.borrow();
        let read = |rel: &str| kept[&ino(rel)].1;
        let whole = kept[&v.stat(&RelPath::default()).unwrap().ino].1;
        // As old as its oldest part; what was read afresh is newer.
        assert_eq!(whole, read("a"));
        assert!(read("a") <= first && read("c") > read("a"));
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
            deadline: Instant::now() + std::time::Duration::from_secs(60),
            stop: &|| false,
        };
        let usage = |rel: &RelPath, hidden, limits: &UsageLimits| {
            super::usage(&v, rel, hidden, limits, &Forgetful).unwrap()
        };
        let u = usage(&RelPath::default(), false, &far);
        assert_eq!(
            u,
            Usage {
                bytes: 120,
                files: 2,
                dirs: 2,
                complete: true
            }
        );
        let u = usage(&RelPath::default(), true, &far);
        assert_eq!((u.bytes, u.files), (123, 3));
        let a = RelPath::parse("a").unwrap();
        assert_eq!(usage(&a, false, &far).bytes, 120);
        let tight = UsageLimits {
            max_entries: 2,
            ..far
        };
        let u = usage(&RelPath::default(), false, &tight);
        assert!(!u.complete);
        assert!(u.files + u.dirs <= 2);
    }
}
