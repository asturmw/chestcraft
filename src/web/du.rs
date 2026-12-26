//! Folder sizes for listings (`fs::tree::usage`):
//!
//! ```text
//! GET <folder>/?du[&hidden=1]       200 {"bytes":N,"files":n,"dirs":n,"complete":true}
//! GET <folder>/?du=each[&hidden=1]  200 application/x-ndjson: a line per subfolder, in the
//!   listing's order and as soon as it is added up, with its "name"; the last line, without
//!   a name, is the folder itself
//! ```
//!
//! `complete` is false when a walk stopped early, then the folder holds at least that much.
//! The listing's script asks for `each` after the page has loaded.
//!
//! At most two answers are worked on at a time; a walk stops after [`MAX_ENTRIES`] entries
//! or [`MAX_TIME`]. Results are kept for [`TTL`], keyed by the folder's inode and change
//! time (which changes when something is added to or removed from the folder itself; deeper
//! changes show after the TTL). A walk also keeps the sums of the folders it goes through,
//! down to [`KEEP_DEPTH`] levels: opening one of them, or asking for its parent, doesn't
//! read them again.
//!
//! A page that wants a folder's size in its own markup (a share's "Download all") asks
//! [`FolderSizes::quick`]: the cached size, or a walk that gives up after [`QUICK_ENTRIES`]
//! entries or [`QUICK_TIME`], so the page never waits for a big folder.

use crate::fs::path::RelPath;
use crate::fs::tree::{Subtotals, Usage, UsageLimits, usage};
use crate::fs::volume::{Meta, VolumeRoot};
use axum::body::Body;
use bytes::Bytes;
use serde::Serialize;
use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

pub const TTL: Duration = Duration::from_secs(300);
pub const MAX_ENTRIES: u64 = 2_000_000;
pub const MAX_TIME: Duration = Duration::from_secs(15);
pub const QUICK_ENTRIES: u64 = 5_000;
pub const QUICK_TIME: Duration = Duration::from_millis(100);
/// Levels below the folder asked for whose sums are kept.
const KEEP_DEPTH: u32 = 3;
const MAX_CACHED: usize = 20_000;
const PARALLEL: usize = 2;
/// Folders `each` answers for at most.
const EACH_CAP: usize = 20_000;
/// Lines wait this long for more before they are sent.
const FLUSH_EVERY: Duration = Duration::from_millis(50);
/// Pieces a slow client may be behind; then the answer ends, so it can't hold up others.
const EACH_BACKLOG: usize = 256;

type Key = (u64, u64, i64, u32, bool);

#[derive(Clone)]
pub struct FolderSizes {
    walks: Arc<Semaphore>,
    known: Arc<Known>,
}

impl Default for FolderSizes {
    fn default() -> Self {
        FolderSizes {
            walks: Arc::new(Semaphore::new(PARALLEL)),
            known: Arc::default(),
        }
    }
}

/// The sums of folders, and when the oldest part of each was read.
#[derive(Default)]
struct Known(Mutex<HashMap<Key, (Instant, Usage)>>);

fn key(folder: &Meta, include_hidden: bool) -> Key {
    (
        folder.dev,
        folder.ino,
        folder.ctime,
        folder.ctime_nsec,
        include_hidden,
    )
}

impl Known {
    fn lock(&self) -> MutexGuard<'_, HashMap<Key, (Instant, Usage)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, key: &Key) -> Option<(Instant, Usage)> {
        self.lock()
            .get(key)
            .filter(|(at, _)| at.elapsed() < TTL)
            .copied()
    }
}

/// The view of [`Known`] a walk works with.
struct Memo<'a> {
    known: &'a Known,
    include_hidden: bool,
}

impl Subtotals for Memo<'_> {
    fn known(&self, folder: &Meta) -> Option<(Instant, Usage)> {
        self.known.get(&key(folder, self.include_hidden))
    }

    fn keep(&self, folder: &Meta, depth: u32, read: Instant, sum: Usage) {
        if depth > KEEP_DEPTH {
            return;
        }
        let mut known = self.known.lock();
        if known.len() >= MAX_CACHED {
            // Only what someone asked for makes room for itself.
            if depth > 0 {
                return;
            }
            known.retain(|_, (at, _)| at.elapsed() < TTL);
            if known.len() >= MAX_CACHED {
                known.clear();
            }
        }
        known.insert(key(folder, self.include_hidden), (read, sum));
    }
}

/// One line of `?du=each`.
#[derive(Serialize)]
struct Line<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(flatten)]
    sum: Usage,
}

/// Where the lines of `?du=each` go.
struct Lines {
    tx: mpsc::Sender<io::Result<Bytes>>,
    buf: Vec<u8>,
    sent: Instant,
}

impl Lines {
    /// False once the client is gone (or far behind).
    fn push(&mut self, line: &Line) -> bool {
        if serde_json::to_writer(&mut self.buf, line).is_err() {
            return false;
        }
        self.buf.push(b'\n');
        self.sent.elapsed() < FLUSH_EVERY || self.flush()
    }

    fn flush(&mut self) -> bool {
        self.sent = Instant::now();
        let lines = Bytes::from(std::mem::take(&mut self.buf));
        self.tx.try_send(Ok(lines)).is_ok()
    }
}

impl FolderSizes {
    fn walk(
        &self,
        vol: &VolumeRoot,
        rel: &RelPath,
        include_hidden: bool,
        (max_entries, time): (u64, Duration),
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Usage> {
        let memo = Memo {
            known: &self.known,
            include_hidden,
        };
        let limits = UsageLimits {
            max_entries,
            deadline: Instant::now() + time,
            stop,
        };
        usage(vol, rel, include_hidden, &limits, &memo)
    }

    /// The size of `rel` (a folder in `vol`), from the cache or a new walk.
    pub async fn get(
        &self,
        vol: Arc<VolumeRoot>,
        rel: RelPath,
        include_hidden: bool,
    ) -> io::Result<Usage> {
        if let Some(u) = self.cached(&vol, &rel, include_hidden).await? {
            return Ok(u);
        }
        let _walk = self.walks.acquire().await.map_err(io::Error::other)?;
        let sizes = self.clone();
        tokio::task::spawn_blocking(move || {
            // Another request may have walked it while this one waited: `usage` looks first.
            sizes.walk(&vol, &rel, include_hidden, (MAX_ENTRIES, MAX_TIME), &|| {
                false
            })
        })
        .await
        .map_err(io::Error::other)?
    }

    /// The whole size of `rel` when it is known or quick to add up, for a page that shows
    /// it at once. None: the folder is too big for that (or unreadable); [`Self::get`]
    /// finds out.
    pub async fn quick(
        &self,
        vol: Arc<VolumeRoot>,
        rel: RelPath,
        include_hidden: bool,
    ) -> Option<Usage> {
        let sizes = self.clone();
        tokio::task::spawn_blocking(move || {
            sizes.walk(
                &vol,
                &rel,
                include_hidden,
                (QUICK_ENTRIES, QUICK_TIME),
                &|| false,
            )
        })
        .await
        .ok()?
        .ok()
        .filter(|u| u.complete)
    }

    /// The body of `?du=each`: the sizes of the folders in `rel`, then its own.
    pub fn each(&self, vol: Arc<VolumeRoot>, rel: RelPath, include_hidden: bool) -> Body {
        let (tx, rx) = mpsc::channel(EACH_BACKLOG);
        let sizes = self.clone();
        tokio::spawn(async move {
            // Leaving while in the queue costs nothing.
            let walk = tokio::select! {
                walk = sizes.walks.clone().acquire_owned() => walk,
                () = tx.closed() => return,
            };
            tokio::task::spawn_blocking(move || {
                let _walk = walk;
                let mut lines = Lines {
                    tx,
                    buf: Vec::new(),
                    sent: Instant::now(),
                };
                if let Err(e) = sizes.lines(&vol, &rel, include_hidden, &mut lines) {
                    tracing::warn!(volume = %vol.name(), path = %rel, "folder sizes: {e}");
                }
            });
        });
        super::stream::body_from_channel(rx, None)
    }

    fn lines(
        &self,
        vol: &VolumeRoot,
        rel: &RelPath,
        include_hidden: bool,
        out: &mut Lines,
    ) -> io::Result<()> {
        let limits = (MAX_ENTRIES, MAX_TIME);
        let mut all = true;
        for name in vol.subdirs(rel, include_hidden, EACH_CAP)?.iter() {
            let Ok(sub) = rel.join(name) else { continue };
            let tx = out.tx.clone();
            // An unreadable folder has no size; the others still do.
            let Ok(sum) = self.walk(vol, &sub, include_hidden, limits, &|| tx.is_closed()) else {
                continue;
            };
            all &= sum.complete;
            let name = Some(name.as_str());
            if !out.push(&Line { name, sum }) {
                return Ok(());
            }
        }
        // Mostly known by now. After a folder that was too big it would only take as long
        // again to be incomplete too.
        if all {
            let tx = out.tx.clone();
            let sum = self.walk(vol, rel, include_hidden, limits, &|| tx.is_closed())?;
            out.push(&Line { name: None, sum });
        }
        out.flush();
        Ok(())
    }

    async fn cached(
        &self,
        vol: &Arc<VolumeRoot>,
        rel: &RelPath,
        include_hidden: bool,
    ) -> io::Result<Option<Usage>> {
        let meta = {
            let (vol, rel) = (vol.clone(), rel.clone());
            tokio::task::spawn_blocking(move || vol.stat(&rel))
                .await
                .map_err(io::Error::other)??
        };
        Ok(self
            .known
            .get(&key(&meta, include_hidden))
            .map(|(_, sum)| sum))
    }
}
