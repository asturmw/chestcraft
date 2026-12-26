//! When the monitor runs `zpool` and `zfs`, and what it keeps from one reading to the next.
//!
//! Pool states and error counters have to alert within a minute, so `zpool status` runs for
//! every reading. Sizes and datasets move slowly: `zpool list` and `zfs list` run every
//! [`SLOW_SECS`], or for every reading while somebody looks ("watched"). Listing the
//! snapshots costs more than all the rest together (one line per snapshot, hundreds of
//! them), so that runs only when a dataset's `snapshots_changed` says there is something
//! new, and once an hour in case it doesn't.
//!
//! Old values never cover up a tool that fails: the source is [`Probe::Failed`] for this
//! reading, and what was kept from it is dropped, so the next reading tries again.

use super::{DatasetInfo, Probe, cmd, zfs, zpool};
use crate::config::AlertsConfig;
use crate::tools::{ZFS, ZPOOL};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Slow sources are read this often while nobody looks.
pub const SLOW_SECS: i64 = 5 * 60;
/// The snapshots are listed again after this long, whatever `snapshots_changed` says.
const LISTING_MAX_AGE: i64 = 3600;
/// The same for an OpenZFS without `snapshots_changed`.
const LISTING_MAX_AGE_OLD: i64 = 600;
/// `snapshots_changed` has whole seconds: a change this close to the listing may have a twin
/// in the same second that the listing missed.
const SAME_SECOND: i64 = 2;
/// How long a `zpool` or `zfs` call may take.
const TOOL_TIMEOUT: Duration = Duration::from_secs(20);

/// The storage tools of this machine; tests answer in their place.
pub trait Tools: Sync {
    /// Is ZFS on this machine (tools installed and the module loaded)?
    fn has_zfs(&self, sys: &Path) -> bool;

    fn run(
        &self,
        prog: &'static str,
        args: &'static [&'static str],
    ) -> impl Future<Output = Result<cmd::Output, String>> + Send;

    fn now(&self) -> i64 {
        jiff::Timestamp::now().as_second()
    }
}

pub struct System;

impl Tools for System {
    fn has_zfs(&self, sys: &Path) -> bool {
        Path::new(ZPOOL).exists() && sys.join("module/zfs").exists()
    }

    async fn run(
        &self,
        prog: &'static str,
        args: &'static [&'static str],
    ) -> Result<cmd::Output, String> {
        cmd::run(prog, args, TOOL_TIMEOUT).await
    }
}

/// A value and when it was read.
#[derive(Debug, Clone)]
pub struct Kept<T> {
    pub at: i64,
    pub value: T,
}

/// Is something from `at` older than `max` seconds? A time in the future (the clock was set
/// back) counts as too old.
pub fn older_than(at: i64, now: i64, max: i64) -> bool {
    !(0..max).contains(&(now - at))
}

/// Must a slow source be read for this reading?
pub fn slow_due<T>(kept: Option<&Kept<T>>, watched: bool, now: i64) -> bool {
    watched || kept.is_none_or(|k| older_than(k.at, now, SLOW_SECS))
}

/// Like [`slow_due`], for the datasets: also due as soon as a newest snapshot passes its age
/// limit, so that an alert never comes from an old list while a new snapshot exists.
pub fn datasets_due(
    kept: Option<&Kept<Vec<DatasetInfo>>>,
    alerts: &AlertsConfig,
    watched: bool,
    now: i64,
) -> bool {
    slow_due(kept, watched, now)
        || kept.is_some_and(|k| {
            k.value.iter().any(|d| {
                let newest = d.ds.newest_snapshot;
                newest
                    .zip(alerts.snapshot_limit(&d.ds.name))
                    .is_some_and(|(t, limit)| k.at - t <= limit && now - t > limit)
            })
        })
}

/// Dataset → its `snapshots_changed`.
type Changed = BTreeMap<String, Option<i64>>;

/// The last snapshot listing.
#[derive(Debug)]
struct Listing {
    at: i64,
    /// What `snapshots_changed` said just before it.
    changed: Changed,
    counts: zfs::SnapshotCounts,
}

/// Must the snapshots be listed again, now that the datasets say `changed`?
fn listing_due(kept: Option<&Listing>, changed: &Changed, old_zfs: bool, now: i64) -> bool {
    let Some(k) = kept else {
        return true;
    };
    let max = if old_zfs {
        LISTING_MAX_AGE_OLD
    } else {
        LISTING_MAX_AGE
    };
    older_than(k.at, now, max)
        || k.changed != *changed
        || k.changed
            .values()
            .flatten()
            .any(|t| (k.at - t).abs() <= SAME_SECOND)
}

/// Reads the pools; keeps their sizes.
#[derive(Debug, Default)]
pub struct Pools {
    usage: Option<Kept<BTreeMap<String, zpool::Usage>>>,
}

impl Pools {
    /// When the sizes in use were read.
    pub fn usage_at(&self) -> Option<i64> {
        self.usage.as_ref().map(|u| u.at)
    }

    /// The pools with their state now and their sizes from at most [`SLOW_SECS`] ago.
    pub async fn read(
        &mut self,
        tools: &impl Tools,
        watched: bool,
        now: i64,
    ) -> Probe<Vec<zpool::Pool>> {
        match self.try_read(tools, watched, now).await {
            Ok(p) => Probe::Ok(p),
            Err(e) => Probe::Failed(e),
        }
    }

    async fn try_read(
        &mut self,
        tools: &impl Tools,
        watched: bool,
        now: i64,
    ) -> Result<Vec<zpool::Pool>, String> {
        let due = slow_due(self.usage.as_ref(), watched, now);
        let (status, list) = tokio::join!(tools.run(ZPOOL, zpool::STATUS_ARGS), async {
            match due {
                true => Some(usage(tools).await),
                false => None,
            }
        });
        let mut list_error = None;
        if let Some(l) = list {
            self.usage = l
                .map_err(|e| list_error = Some(e))
                .ok()
                .map(|value| Kept { at: now, value });
        }
        let mut pools = zpool::parse_status(&status?.into_stdout("zpool status")?)?;
        if let Some(e) = list_error {
            return Err(e);
        }
        let known = |u: &Kept<BTreeMap<String, zpool::Usage>>| {
            pools.iter().all(|p| u.value.contains_key(&p.name))
        };
        // A pool that was just imported or created.
        if !due && !self.usage.as_ref().is_some_and(known) {
            self.usage = None;
            let value = usage(tools).await?;
            self.usage = Some(Kept { at: now, value });
        }
        if let Some(u) = &self.usage {
            zpool::add_usage(&mut pools, &u.value);
        }
        Ok(pools)
    }
}

/// Reads the datasets; keeps the snapshot listing.
#[derive(Debug, Default)]
pub struct Datasets {
    listing: Option<Listing>,
    /// This OpenZFS doesn't know `snapshots_changed` (remembered until the server restarts).
    old_zfs: bool,
}

impl Datasets {
    /// The datasets now, with their snapshot numbers.
    pub async fn read(&mut self, tools: &impl Tools) -> Probe<Vec<zfs::Dataset>> {
        match self.try_read(tools).await {
            Ok(d) => Probe::Ok(d),
            Err(e) => Probe::Failed(e),
        }
    }

    async fn try_read(&mut self, tools: &impl Tools) -> Result<Vec<zfs::Dataset>, String> {
        let mut out = None;
        if !self.old_zfs {
            let o = tools.run(ZFS, zfs::LIST_ARGS).await?;
            if !o.success() && zfs::lacks_snapshots_changed(&o.stderr) {
                tracing::info!(
                    "this OpenZFS has no snapshots_changed property: listing the snapshots every {} minutes",
                    LISTING_MAX_AGE_OLD / 60
                );
                self.old_zfs = true;
            } else {
                out = Some(o);
            }
        }
        let out = match out {
            Some(o) => o,
            None => tools.run(ZFS, zfs::LIST_ARGS_OLD).await?,
        };
        let mut datasets = zfs::parse_list(&out.into_stdout("zfs list")?)?;
        let changed: Changed = datasets
            .iter()
            .map(|d| (d.name.clone(), d.snapshots_changed))
            .collect();
        let now = tools.now();
        if listing_due(self.listing.as_ref(), &changed, self.old_zfs, now) {
            self.listing = None;
            let text = tools
                .run(ZFS, zfs::SNAPSHOT_ARGS)
                .await?
                .into_stdout("zfs list -t snapshot")?;
            self.listing = Some(Listing {
                at: now,
                changed,
                counts: zfs::parse_snapshots(&text)?,
            });
        }
        if let Some(l) = &self.listing {
            zfs::add_snapshots(&mut datasets, &l.counts);
        }
        Ok(datasets)
    }
}

async fn usage(tools: &impl Tools) -> Result<BTreeMap<String, zpool::Usage>, String> {
    let out = tools.run(ZPOOL, zpool::LIST_ARGS).await?;
    zpool::parse_list(&out.into_stdout("zpool list")?)
}

#[cfg(test)]
pub(super) mod fake {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, Ordering};

    pub fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!("{}/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    /// Tools that answer from fixtures (tests change the answers) and note every call.
    pub struct Fake {
        pub now: AtomicI64,
        pub calls: Mutex<Vec<&'static str>>,
        pub status: Mutex<String>,
        pub usage: Mutex<String>,
        pub list: Mutex<String>,
        pub snapshots: Mutex<String>,
        /// Calls (as in `calls`) that fail for now.
        pub broken: Mutex<Vec<&'static str>>,
        /// Behave like an OpenZFS without `snapshots_changed`.
        pub old: bool,
    }

    impl Fake {
        pub fn new(now: i64) -> Fake {
            Fake {
                now: AtomicI64::new(now),
                calls: Mutex::default(),
                status: Mutex::new(fixture("zpool-status-raidz1.json")),
                usage: Mutex::new(fixture("zpool-list.json")),
                list: Mutex::new(fixture("zfs-list.json")),
                snapshots: Mutex::new(fixture("zfs-snapshots.txt")),
                broken: Mutex::default(),
                old: false,
            }
        }

        /// Move the clock on; returns the new time.
        pub fn later(&self, secs: i64) -> i64 {
            self.now.fetch_add(secs, Ordering::Relaxed) + secs
        }

        /// The calls since the last time, sorted.
        pub fn took(&self) -> Vec<&'static str> {
            let mut c = std::mem::take(&mut *self.calls.lock().unwrap());
            c.sort();
            c
        }

        pub fn fail(&self, calls: &[&'static str]) {
            *self.broken.lock().unwrap() = calls.to_vec();
        }

        pub fn replace(&self, what: &Mutex<String>, from: &str, to: &str) {
            let mut w = what.lock().unwrap();
            assert!(w.contains(from), "{from} isn't in the output");
            *w = w.replace(from, to);
        }
    }

    impl Tools for Fake {
        fn has_zfs(&self, _: &Path) -> bool {
            true
        }

        async fn run(
            &self,
            prog: &'static str,
            args: &'static [&'static str],
        ) -> Result<cmd::Output, String> {
            let (call, answer) = if args == zpool::STATUS_ARGS {
                ("status", &self.status)
            } else if args == zpool::LIST_ARGS {
                ("usage", &self.usage)
            } else if args == zfs::LIST_ARGS || args == zfs::LIST_ARGS_OLD {
                ("list", &self.list)
            } else {
                assert_eq!((prog, args), (ZFS, zfs::SNAPSHOT_ARGS));
                ("snapshots", &self.snapshots)
            };
            self.calls.lock().unwrap().push(call);
            let failed = |stderr: &str| {
                Ok(cmd::Output {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: stderr.into(),
                })
            };
            if self.old && args == zfs::LIST_ARGS {
                return failed("bad property list: invalid property 'snapshots_changed'");
            }
            if self.broken.lock().unwrap().contains(&call) {
                return failed("pool I/O is currently suspended");
            }
            Ok(cmd::Output {
                code: Some(0),
                stdout: answer.lock().unwrap().clone().into_bytes(),
                stderr: String::new(),
            })
        }

        fn now(&self) -> i64 {
            self.now.load(Ordering::Relaxed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;
    use crate::config::Config;

    /// Hours after everything in the fixtures.
    const T0: i64 = 1_793_964_000;

    fn listing(at: i64, changed: &[(&str, Option<i64>)]) -> Listing {
        Listing {
            at,
            changed: signature(changed),
            counts: Default::default(),
        }
    }

    fn signature(changed: &[(&str, Option<i64>)]) -> Changed {
        changed.iter().map(|(n, t)| (n.to_string(), *t)).collect()
    }

    #[test]
    fn when_to_list_the_snapshots() {
        let same = [("tank", None), ("tank/a", Some(T0 - 500))];
        let l = listing(T0, &same);
        let sig = signature(&same);
        assert!(listing_due(None, &sig, false, T0));
        assert!(!listing_due(Some(&l), &sig, false, T0 + 60));
        assert!(!listing_due(Some(&l), &sig, false, T0 + 3599));
        // The hourly safety net; ten minutes without the property.
        assert!(listing_due(Some(&l), &sig, false, T0 + 3600));
        assert!(!listing_due(Some(&l), &sig, true, T0 + 599));
        assert!(listing_due(Some(&l), &sig, true, T0 + 600));
        // The clock was set back.
        assert!(listing_due(Some(&l), &sig, false, T0 - 10));
        // Changed again, for the first time, a dataset came or went.
        for other in [
            &[("tank", None), ("tank/a", Some(T0 + 20))][..],
            &[("tank", Some(T0 + 20)), ("tank/a", Some(T0 - 500))],
            &[("tank", None), ("tank/a", None)],
            &[("tank", None)],
            &[("tank", None), ("tank/a", Some(T0 - 500)), ("tank/b", None)],
            &[("tank", None), ("tank/b", Some(T0 - 500))],
        ] {
            let sig = signature(other);
            assert!(listing_due(Some(&l), &sig, false, T0 + 60), "{other:?}");
        }
    }

    #[test]
    fn a_change_in_the_listing_second_is_checked_again() {
        for (changed, again) in [
            (T0 - 3, false),
            (T0 - 2, true),
            (T0, true),
            (T0 + 2, true),
            // A clock that was wrong once doesn't mean listing forever.
            (T0 + 86_400, false),
        ] {
            let same = [("tank/a", Some(changed))];
            assert_eq!(
                listing_due(Some(&listing(T0, &same)), &signature(&same), false, T0 + 60),
                again,
                "{}",
                changed - T0
            );
        }
        // The listing a minute later is late enough.
        let same = [("tank/a", Some(T0))];
        let l = listing(T0 + 60, &same);
        assert!(!listing_due(Some(&l), &signature(&same), false, T0 + 120));
    }

    #[test]
    fn slow_sources_wait_five_minutes_unless_watched() {
        let k = Kept { at: T0, value: () };
        assert!(slow_due::<()>(None, false, T0));
        assert!(!slow_due(Some(&k), false, T0 + 299));
        assert!(slow_due(Some(&k), false, T0 + 300));
        assert!(slow_due(Some(&k), false, T0 - 1));
        assert!(slow_due(Some(&k), true, T0 + 1));
    }

    #[test]
    fn a_snapshot_limit_is_checked_with_fresh_data() {
        let cfg = Config::from_toml_str(
            "[server]\npublic_url = \"https://files.example.org\"\n[alerts.snapshots]\n\"tank/docs\" = \"2h\"\n",
        )
        .unwrap();
        // tank/docs: newest snapshot at 09:00.
        let newest = 1_793_955_600;
        let read = |at: i64| Kept {
            at,
            value: zfs::parse(
                fake::fixture("zfs-list.json").as_bytes(),
                fake::fixture("zfs-snapshots.txt").as_bytes(),
            )
            .unwrap()
            .into_iter()
            .map(|ds| DatasetInfo {
                ds,
                volumes: vec![],
                trash: 0,
            })
            .collect(),
        };
        let due = |k: &Kept<_>, now| datasets_due(Some(k), &cfg.alerts, false, now);
        let limit = newest + 7200;
        let k = read(limit - 100);
        assert!(!due(&k, limit));
        assert!(due(&k, limit + 1));
        // It really is that old: no reading every minute from then on.
        let k = read(limit + 1);
        assert!(!due(&k, limit + 61));
        assert!(due(&k, limit + 301));
        // Datasets without a rule don't count.
        let none = Config::from_toml_str("[server]\npublic_url = \"https://files.example.org\"\n");
        let none = none.unwrap().alerts;
        assert!(!datasets_due(
            Some(&read(limit - 100)),
            &none,
            false,
            limit + 1
        ));
    }

    #[tokio::test]
    async fn pools_merge_fresh_states_with_kept_sizes() {
        let (f, mut z) = (Fake::new(T0), Pools::default());
        let p = z.read(&f, false, T0).await;
        assert_eq!(p.ok().unwrap()[0].size, 11_991_548_690_432);
        assert_eq!(f.took(), ["status", "usage"]);
        // Degraded a minute later: known at once, with the sizes from before.
        f.replace(&f.status, "\"ONLINE\"", "\"DEGRADED\"");
        let p = z.read(&f, false, f.later(60)).await;
        let p = &p.ok().unwrap()[0];
        assert_eq!((p.state.as_str(), p.capacity), ("DEGRADED", 67));
        assert_eq!(p.size, 11_991_548_690_432);
        assert_eq!(f.took(), ["status"]);
        assert_eq!(z.usage_at(), Some(T0));
        // Watched, or five minutes old: sizes too.
        z.read(&f, true, f.later(60)).await;
        assert_eq!(f.took(), ["status", "usage"]);
        z.read(&f, false, f.later(240)).await;
        assert_eq!(f.took(), ["status"]);
        z.read(&f, false, f.later(60)).await;
        assert_eq!(f.took(), ["status", "usage"]);
    }

    #[tokio::test]
    async fn a_new_pool_gets_its_size_at_once() {
        let (f, mut z) = (Fake::new(T0), Pools::default());
        z.read(&f, false, T0).await;
        f.took();
        *f.status.lock().unwrap() = fake::fixture("zpool-status-degraded.json");
        *f.usage.lock().unwrap() = fake::fixture("zpool-list-two.json");
        let p = z.read(&f, false, f.later(60)).await;
        assert_eq!(p.ok().unwrap()[1].capacity, 83);
        assert_eq!(f.took(), ["status", "usage"]);
        z.read(&f, false, f.later(60)).await;
        assert_eq!(f.took(), ["status"]);
    }

    #[tokio::test]
    async fn failures_show_and_are_retried_the_next_minute() {
        let (f, mut z) = (Fake::new(T0), Pools::default());
        z.read(&f, false, T0).await;
        // `zpool status` fails between two slow readings: the kept sizes don't hide it.
        f.fail(&["status"]);
        let p = z.read(&f, false, f.later(60)).await;
        assert_eq!(
            p.failed(),
            Some("zpool status: pool I/O is currently suspended")
        );
        // `zpool list` fails while watched, with sizes only a minute old.
        f.fail(&["usage"]);
        let p = z.read(&f, true, f.later(60)).await;
        assert!(p.failed().unwrap().starts_with("zpool list: "));
        // Still failing a minute later, although nobody watches any more.
        f.took();
        let p = z.read(&f, false, f.later(60)).await;
        assert!(p.failed().is_some());
        assert_eq!(f.took(), ["status", "usage"]);
        f.fail(&[]);
        assert!(z.read(&f, false, f.later(60)).await.ok().is_some());
        assert_eq!(f.took(), ["status", "usage"]);
        // Garbage counts as a failure too.
        *f.usage.lock().unwrap() = "<html>".into();
        let p = z.read(&f, true, f.later(60)).await;
        assert!(p.failed().unwrap().contains("unexpected output"));
        assert_eq!(z.usage_at(), None);
    }

    #[tokio::test]
    async fn snapshots_are_listed_when_something_changed() {
        let (f, mut z) = (Fake::new(T0), Datasets::default());
        let docs = |p: &Probe<Vec<zfs::Dataset>>| {
            let d = p.ok().unwrap().iter().find(|d| d.name == "tank/docs");
            d.map(|d| (d.snapshots, d.newest_snapshot)).unwrap()
        };
        let first = z.read(&f).await;
        assert_eq!(docs(&first), (4, Some(1_793_955_600)));
        assert_eq!(f.took(), ["list", "snapshots"]);
        f.later(300);
        assert_eq!(z.read(&f).await, first);
        assert_eq!(f.took(), ["list"]);
        // A new snapshot.
        f.replace(&f.list, "1793955603", &(T0 + 400).to_string());
        f.snapshots
            .lock()
            .unwrap()
            .push_str(&format!("tank/docs@new\t{}\n", T0 + 399));
        f.later(300);
        assert_eq!(docs(&z.read(&f).await), (5, Some(T0 + 399)));
        assert_eq!(f.took(), ["list", "snapshots"]);
        // An hour after the last listing, anyway.
        f.later(3540);
        z.read(&f).await;
        assert_eq!(f.took(), ["list"]);
        f.later(60);
        z.read(&f).await;
        assert_eq!(f.took(), ["list", "snapshots"]);
    }

    #[tokio::test]
    async fn a_failed_snapshot_list_is_retried() {
        let (f, mut z) = (Fake::new(T0), Datasets::default());
        f.fail(&["snapshots"]);
        let p = z.read(&f).await;
        assert!(p.failed().unwrap().starts_with("zfs list -t snapshot: "));
        f.fail(&["list"]);
        let p = z.read(&f).await;
        assert!(p.failed().unwrap().starts_with("zfs list: "));
        f.fail(&[]);
        f.took();
        assert!(z.read(&f).await.ok().is_some());
        assert_eq!(f.took(), ["list", "snapshots"]);
        assert!(!z.old_zfs, "an ordinary failure isn't an old ZFS");
    }

    #[tokio::test]
    async fn old_zfs_lists_every_ten_minutes() {
        let mut f = Fake::new(T0);
        f.old = true;
        // Its output has no such column.
        f.replace(&f.list, "snapshots_changed", "something_else");
        let mut z = Datasets::default();
        let p = z.read(&f).await;
        assert!(p.ok().unwrap().iter().any(|d| d.snapshots == 4));
        // Refused once, then asked without the property.
        assert_eq!(f.took(), ["list", "list", "snapshots"]);
        f.later(300);
        z.read(&f).await;
        assert_eq!(f.took(), ["list"]);
        f.later(300);
        z.read(&f).await;
        assert_eq!(f.took(), ["list", "snapshots"]);
    }
}
