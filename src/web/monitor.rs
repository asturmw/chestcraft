//! The health monitor: a snapshot of the machine every minute, alert rules over it, and
//! messages to the alert channels; one reading per hour for the charts; the weekly digest.
//! Pages and tools that show the snapshot call [`Monitor::watch`]: while somebody looks, the
//! slow parts are read every minute too, else every five.
//! Events from requests (an admin signing in from a new address, a share slowed down by
//! wrong passwords, public uploads) go out through [`raise`]. A database heartbeat every
//! minute and the age of the newest snapshot feed `/healthz` ([`Monitor::problems`]).

use super::Shared;
use crate::config::WeeklyTime;
use crate::health::alerts::{
    self, Active, Baseline, Change, Cooldowns, Event, LogEntry, Msg, Severity,
};
use crate::health::history::{self, Activity, Sample};
use crate::health::storage::{System, older_than};
use crate::health::{self, Roots, Snapshot};
use crate::i18n::Lang;
use crate::notify::{Level, Message};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(60);
const LOG_KEEP_SECS: i64 = 365 * 86_400;
/// Somebody is looking for this long after the last request for the snapshot (the dashboard
/// asks again every 30 seconds).
const WATCH_SECS: i64 = 3 * 60;
/// When somebody starts looking and the slow parts are older than this, a snapshot is taken
/// at once, and never two within this time.
const EARLY_SECS: i64 = 60;
/// Activity readings are at least this far apart: rates over a few seconds are noise.
const ACTIVITY_MIN_SECS: i64 = 30;
/// How long the per-minute activity readings stay in memory.
pub const RECENT_SECS: i64 = 86_400;
/// After a start, `/healthz` says "starting" (not "db"/"monitor") this long while the first
/// heartbeat and snapshot are still missing.
pub const START_GRACE_SECS: i64 = 120;
/// The newest snapshot may be this old before `/healthz` reports the monitor as stuck
/// (the same limit as the dashboard's "stale" verdict).
pub const SNAPSHOT_MAX_AGE: i64 = 5 * 60;
/// The last good database heartbeat may be this old.
pub const HEARTBEAT_MAX_AGE: i64 = 3 * 60;

/// Why `/healthz` answers 503, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Problem {
    /// Just started; no heartbeat or snapshot yet.
    Starting,
    /// The state database doesn't take writes.
    Db,
    /// No fresh snapshot: the monitor loop is stuck.
    Monitor,
    /// A health source fails: the SMART collector's file is missing, broken or stale, or
    /// `zpool`/`zfs`/mdstat can't be read.
    Collector,
}

impl Problem {
    pub fn as_str(self) -> &'static str {
        match self {
            Problem::Starting => "starting",
            Problem::Db => "db",
            Problem::Monitor => "monitor",
            Problem::Collector => "collector",
        }
    }
}

/// Active alerts and counter baselines, by key.
type AlertState = (BTreeMap<String, Active>, BTreeMap<String, Baseline>);

pub struct Monitor {
    latest: RwLock<Option<Arc<Snapshot>>>,
    /// The active alerts as stored in the database; only [`apply`] changes them.
    active: RwLock<BTreeMap<String, Active>>,
    /// The stored counter baselines; None until the stored state was read.
    baselines: Mutex<Option<BTreeMap<String, Baseline>>>,
    history: RwLock<Arc<Vec<(i64, Sample)>>>,
    /// The machine's activity per minute, last day, oldest first (not stored: after a
    /// restart the dashboard falls back to the hourly means).
    recent: RwLock<Arc<Vec<(i64, Activity)>>>,
    /// The activity counters of the previous reading and when it was taken.
    counters_prev: Mutex<Option<(i64, crate::health::host::Counters)>>,
    last_hour: Mutex<i64>,
    /// What a snapshot takes over from the one before.
    cache: tokio::sync::Mutex<health::Cache>,
    /// When somebody last asked for the snapshot; 0 = nobody yet.
    watched: AtomicI64,
    /// When the last early snapshot was taken.
    early: AtomicI64,
    wake: tokio::sync::Notify,
    /// When the server started.
    started: AtomicI64,
    /// Time of the last good database heartbeat; 0 = none yet.
    db_ok: AtomicI64,
    pub cooldowns: Cooldowns,
    pub roots: Roots,
}

impl Default for Monitor {
    fn default() -> Self {
        Monitor {
            latest: RwLock::new(None),
            active: RwLock::new(BTreeMap::new()),
            baselines: Mutex::new(None),
            history: RwLock::new(Arc::new(Vec::new())),
            recent: RwLock::new(Arc::new(Vec::new())),
            counters_prev: Mutex::new(None),
            last_hour: Mutex::new(0),
            cache: Default::default(),
            watched: AtomicI64::new(0),
            early: AtomicI64::new(0),
            wake: tokio::sync::Notify::new(),
            started: AtomicI64::new(super::now()),
            db_ok: AtomicI64::new(0),
            cooldowns: Cooldowns::default(),
            roots: Roots::default(),
        }
    }
}

/// Is an early snapshot worth it for somebody who looks at `now`? `slow_taken` is when the
/// slow parts on show were read, `early` when the last early snapshot was taken. Before the
/// first snapshot there is nothing to hurry: it is on its way.
fn early_due(slow_taken: Option<i64>, early: i64, now: i64) -> bool {
    slow_taken.is_some_and(|t| older_than(t, now, EARLY_SECS)) && older_than(early, now, EARLY_SECS)
}

impl Monitor {
    /// Somebody looks at the snapshot: read all of it every minute for a while. If the slow
    /// parts are old, the next snapshot is taken right away; the caller doesn't wait for it.
    pub fn watch(&self, now: i64) {
        self.watched.store(now, Ordering::Relaxed);
        if self.early_due(now) {
            self.wake.notify_one();
        }
    }

    /// Did somebody look in the last minutes?
    pub fn watched(&self, now: i64) -> bool {
        !older_than(self.watched.load(Ordering::Relaxed), now, WATCH_SECS)
    }

    fn early_due(&self, now: i64) -> bool {
        early_due(
            self.latest().map(|s| s.slow_taken),
            self.early.load(Ordering::Relaxed),
            now,
        )
    }

    /// Wait for the next snapshot's time: a minute, or less when somebody starts looking.
    async fn next_round(&self) {
        let minute = tokio::time::sleep(INTERVAL);
        tokio::pin!(minute);
        loop {
            tokio::select! {
                _ = &mut minute => return,
                _ = self.wake.notified() => {
                    // The call may be from before the snapshot that was just taken.
                    let now = super::now();
                    if self.early_due(now) {
                        self.early.store(now, Ordering::Relaxed);
                        return;
                    }
                }
            }
        }
    }

    /// The active alerts and baselines as stored; the database is read only the first time.
    fn alert_state(&self, db: &crate::db::Db) -> Result<AlertState, crate::db::DbError> {
        let mut baselines = self.baselines.lock().unwrap();
        if let Some(b) = &*baselines {
            return Ok((self.active.read().unwrap().clone(), b.clone()));
        }
        let (a, b): AlertState = db.alert_state()?;
        *self.active.write().unwrap() = a.clone();
        *baselines = Some(b.clone());
        Ok((a, b))
    }

    pub fn latest(&self) -> Option<Arc<Snapshot>> {
        self.latest.read().unwrap().clone()
    }

    pub fn active(&self) -> Vec<Active> {
        let mut v: Vec<Active> = self.active.read().unwrap().values().cloned().collect();
        v.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.since.cmp(&b.since)));
        v
    }

    pub fn history(&self) -> Arc<Vec<(i64, Sample)>> {
        self.history.read().unwrap().clone()
    }

    /// The dashboard's verdict right now.
    pub fn verdict(&self, now: i64) -> alerts::Verdict {
        let age = self.latest().map(|s| now - s.taken);
        alerts::verdict(self.active.read().unwrap().values(), age)
    }

    /// Put a snapshot in place without reading the machine (tests).
    pub fn set_latest(&self, s: Snapshot) {
        *self.latest.write().unwrap() = Some(Arc::new(s));
    }

    pub fn set_history(&self, h: Vec<(i64, Sample)>) {
        *self.history.write().unwrap() = Arc::new(h);
    }

    /// The activity per minute over the last day, oldest first.
    pub fn recent(&self) -> Arc<Vec<(i64, Activity)>> {
        self.recent.read().unwrap().clone()
    }

    /// Put per-minute readings in place (tests).
    pub fn set_recent(&self, r: Vec<(i64, Activity)>) {
        *self.recent.write().unwrap() = Arc::new(r);
    }

    /// Turn the snapshot's counters into a reading and keep it for a day.
    fn record_activity(&self, snap: &Snapshot) {
        let now = snap.taken;
        let reading = {
            let mut prev = self.counters_prev.lock().unwrap();
            // An early snapshot: the next one covers the time.
            if prev
                .as_ref()
                .is_some_and(|(t, _)| !older_than(*t, now, ACTIVITY_MIN_SECS))
            {
                return;
            }
            let r = Activity::reading(&snap.host, prev.as_ref().map(|(t, c)| (c, now - *t)));
            *prev = Some((now, snap.host.counters));
            r
        };
        let mut w = self.recent.write().unwrap();
        // In place, unless a page is just drawing it.
        let v = Arc::make_mut(&mut *w);
        v.retain(|(t, _)| now - t < RECENT_SECS && *t < now);
        v.push((now, reading));
    }

    pub fn started(&self) -> i64 {
        self.started.load(Ordering::Relaxed)
    }

    /// Pretend the server started at `t` (tests).
    pub fn set_started(&self, t: i64) {
        self.started.store(t, Ordering::Relaxed);
    }

    /// Record a good database heartbeat at `t`.
    pub fn db_ok(&self, t: i64) {
        self.db_ok.store(t, Ordering::Relaxed);
    }

    /// What keeps chestcraft or its monitoring from working right now; empty = healthy.
    /// Problems of the machine itself (a degraded pool, a hot disk) don't count: those are
    /// alerts, and the status API reports them.
    pub fn problems(&self, now: i64) -> Vec<Problem> {
        // Nothing yet: fine for a moment after the start, then it's broken.
        let missing = |p: Problem| {
            if now - self.started() < START_GRACE_SECS {
                Problem::Starting
            } else {
                p
            }
        };
        let mut out = Vec::new();
        match self.db_ok.load(Ordering::Relaxed) {
            0 => out.push(missing(Problem::Db)),
            t if now - t > HEARTBEAT_MAX_AGE => out.push(Problem::Db),
            _ => {}
        }
        match self.latest() {
            None => out.push(missing(Problem::Monitor)),
            Some(s) if now - s.taken > SNAPSHOT_MAX_AGE => out.push(Problem::Monitor),
            // Alerts belong to the snapshot they came from; only a fresh one counts.
            Some(_) => {
                let collector = self
                    .active
                    .read()
                    .unwrap()
                    .keys()
                    .any(|k| k.starts_with("smart:") || k.starts_with("probe:"));
                if collector {
                    out.push(Problem::Collector);
                }
            }
        }
        out.sort_by_key(|p| *p as u8);
        out.dedup();
        out
    }
}

/// The language alert messages are written in.
pub fn alert_lang(st: &super::AppState) -> Lang {
    st.i18n
        .by_code(&st.cfg.alerts.language)
        .unwrap_or(crate::i18n::EN)
}

fn level(s: Severity) -> Level {
    match s {
        Severity::Info => Level::Info,
        Severity::Warning => Level::Warning,
        Severity::Critical => Level::Critical,
    }
}

/// The footer of every message: when, and where to look.
fn footer(st: &super::AppState, lang: Lang, now: i64) -> String {
    format!(
        "chestcraft · {}\n{}/.cc/admin/dashboard",
        st.i18n.datetime(lang, now, &st.cfg.server.timezone),
        st.cfg.server.public_url
    )
}

/// What a change looks like in Telegram/ntfy.
pub fn message(st: &super::AppState, change: &Change, now: i64) -> Message {
    let lang = alert_lang(st);
    let i18n = &st.i18n;
    let (level, title, extra) = match change {
        Change::Fired(a) | Change::Escalated(a) => {
            (level(a.severity), a.msg.render(i18n, lang), None)
        }
        Change::Repeated(a) => (
            level(a.severity),
            a.msg.render(i18n, lang),
            Some(i18n.tf(
                lang,
                "alert.still_since",
                &[(
                    "since",
                    &i18n.datetime(lang, a.since, &st.cfg.server.timezone),
                )],
            )),
        ),
        Change::Resolved(a) => (Level::Resolved, a.msg.render_resolved(i18n, lang), None),
        Change::Event(e) => (level(e.severity), e.msg.render(i18n, lang), None),
    };
    let mut body = String::new();
    if let Some(x) = extra {
        body.push_str(&x);
        body.push('\n');
    }
    body.push_str(&footer(st, lang, now));
    Message { level, title, body }
}

/// Send a one-shot event (at most once per `cooldown` seconds for `key`) and log it.
pub fn raise(st: &super::AppState, key: &str, cooldown: i64, severity: Severity, msg: Msg) {
    let now = super::now();
    if !st.health.cooldowns.allow(key, cooldown, now) {
        return;
    }
    let change = Change::Event(Event {
        key: key.to_string(),
        severity,
        msg,
    });
    st.notifier.send(message(st, &change, now));
    let entry = change.log_entry(now);
    let db = st.db.clone();
    tokio::task::spawn_blocking(move || {
        if let Err(e) = db.log_alert(&entry) {
            tracing::warn!("can't log an alert: {e}");
        }
    });
}

/// Evaluate `snap`, store the outcome, and return what to send. Blocking.
pub fn apply(st: &super::AppState, snap: &Snapshot) -> Result<Vec<Change>, crate::db::DbError> {
    let now = snap.taken;
    // Copies, no locks held: a rule that crashes must not take the next rounds with it.
    let (active0, baselines0) = st.health.alert_state(&st.db)?;
    let (mut active, mut baselines) = (active0.clone(), baselines0.clone());
    let findings = alerts::evaluate(snap, &st.cfg.alerts, &active, &mut baselines, now);
    let changes = alerts::step(&mut active, findings, now);
    let log: Vec<LogEntry> = changes.iter().map(|c| c.log_entry(now)).collect();
    // Most minutes nothing changes: skip the (synced) write then. If it fails, memory keeps
    // the stored state, and the next round finds the same changes again.
    if !log.is_empty() || active != active0 || baselines != baselines0 {
        st.db.put_alert_state(&active, &baselines, &log)?;
        *st.health.active.write().unwrap() = active;
        *st.health.baselines.lock().unwrap() = Some(baselines);
    }

    st.health.record_activity(snap);
    let hour = history::hour_of(now);
    let mut last = st.health.last_hour.lock().unwrap();
    if *last != hour {
        let mut sample = Sample::from_snapshot(snap);
        let recent = st.health.recent();
        sample.activity = Activity::mean(
            recent
                .iter()
                .filter(|(t, _)| (hour - 3600..hour).contains(t))
                .map(|(_, a)| a),
        )
        // After a restart within the hour, keep what the earlier run stored for it.
        .or_else(|| {
            st.health
                .history()
                .iter()
                .find(|(t, _)| *t == hour)
                .and_then(|(_, s)| s.activity)
        });
        if !sample.is_empty() {
            st.db.put_history(hour, &sample)?;
            let mut h: Vec<(i64, Sample)> = st.health.history().as_ref().clone();
            h.retain(|(t, _)| *t != hour && now - t < history::KEEP_SECS);
            h.push((hour, sample));
            st.health.set_history(h);
        }
        st.db
            .prune_health(now - LOG_KEEP_SECS, now - history::KEEP_SECS)?;
        *last = hour;
    }
    Ok(changes)
}

/// One round: read the machine, evaluate, notify.
pub async fn tick(st: &Shared) {
    let snap = health::gather(
        &st.cfg,
        &st.db,
        &st.volumes,
        &st.health.roots,
        &System,
        &mut *st.health.cache.lock().await,
        st.health.watched(super::now()),
    )
    .await;
    let snap = Arc::new(snap);
    let (st2, s2) = (st.clone(), snap.clone());
    let changes = tokio::task::spawn_blocking(move || apply(&st2, &s2)).await;
    match changes {
        Ok(Ok(changes)) => {
            for c in &changes {
                st.notifier.send(message(st, c, snap.taken));
            }
        }
        Ok(Err(e)) => tracing::error!("can't store the alert state: {e}"),
        Err(_) => tracing::error!("evaluating alerts crashed"),
    }
    *st.health.latest.write().unwrap() = Some(snap);
}

/// Write to the database once a minute; `/healthz` reports it when that stops working. A
/// write that hangs simply never reports back, so the last good time ages.
async fn heartbeat(st: Shared) {
    let mut failing = false;
    loop {
        let db = st.db.clone();
        let now = super::now();
        match tokio::task::spawn_blocking(move || db.heartbeat(now)).await {
            Ok(Ok(())) => {
                st.health.db_ok(now);
                if failing {
                    tracing::info!("the database takes writes again");
                    failing = false;
                }
            }
            Ok(Err(e)) => {
                if !failing {
                    tracing::error!("database heartbeat failed: {e}");
                    failing = true;
                }
            }
            Err(_) => tracing::error!("database heartbeat crashed"),
        }
        tokio::time::sleep(INTERVAL).await;
    }
}

/// Seconds from `now` until the next `at` (weekday + time) in `tz`.
pub fn secs_until_weekly(at: WeeklyTime, tz: &TimeZone, now: Timestamp) -> u64 {
    let mut date = now.to_zoned(tz.clone()).date();
    for _ in 0..9 {
        if date.weekday() == at.weekday
            && let Ok(t) = date
                .at(at.time.hour as i8, at.time.minute as i8, 0, 0)
                .to_zoned(tz.clone())
            && t.timestamp() > now
        {
            return (t.timestamp().as_second() - now.as_second()).max(1) as u64;
        }
        date = date.tomorrow().unwrap_or(date);
    }
    7 * 86_400
}

/// The weekly summary: proves the alert path works and gives the key numbers.
pub fn digest(
    st: &super::AppState,
    snap: Option<&Snapshot>,
    active: &[Active],
    now: i64,
) -> Message {
    let lang = alert_lang(st);
    let i = &st.i18n;
    let mut lines = Vec::new();
    if active.is_empty() {
        lines.push(i.t(lang, "digest.all_ok").to_string());
    } else {
        lines.push(i.tn(lang, "digest.active", active.len() as u64, &[]));
        for a in active.iter().take(10) {
            lines.push(format!("• {}", a.msg.render(i, lang)));
        }
    }
    if let Some(s) = snap {
        for p in s.pools.ok().into_iter().flatten() {
            let scrub = p
                .scan
                .as_ref()
                .filter(|sc| sc.is_scrub())
                .map(|sc| {
                    i.tf(
                        lang,
                        "digest.scrub",
                        &[(
                            "age",
                            &alerts::age(i, lang, now - sc.end.unwrap_or(sc.start)),
                        )],
                    )
                })
                .unwrap_or_default();
            lines.push(i.tf(
                lang,
                "digest.pool",
                &[
                    ("pool", &p.name),
                    ("state", &p.state),
                    ("percent", &p.capacity.to_string()),
                    ("free", &i.size(lang, p.free)),
                    ("scrub", &scrub),
                ],
            ));
        }
        for a in s.md.ok().into_iter().flatten() {
            lines.push(format!("{}: {} [{}]", a.name, a.level, a.status));
        }
        let temps: Vec<i32> = s
            .disks
            .iter()
            .filter_map(|d| d.smart.as_ref()?.temp)
            .collect();
        if !s.disks.is_empty() {
            lines.push(
                i.tf(
                    lang,
                    "digest.disks",
                    &[
                        ("count", &s.disks.len().to_string()),
                        (
                            "hottest",
                            &temps
                                .iter()
                                .max()
                                .map(|t| format!("{t} °C"))
                                .unwrap_or_else(|| "–".into()),
                        ),
                    ],
                ),
            );
        }
        if let Some(fs) = s.host.root_fs {
            lines.push(i.tf(
                lang,
                "digest.rootfs",
                &[("percent", &fs.percent().to_string())],
            ));
        }
    }
    lines.push(footer(st, lang, now));
    Message {
        level: if active.iter().any(|a| a.severity == Severity::Critical) {
            Level::Critical
        } else if active.is_empty() {
            Level::Info
        } else {
            Level::Warning
        },
        title: i.t(lang, "digest.title").to_string(),
        body: lines.join("\n"),
    }
}

pub fn spawn(st: Shared) {
    // Alerts already active keep their state across restarts.
    {
        let st = st.clone();
        tokio::spawn(async move {
            let since = super::now() - history::KEEP_SECS;
            let st2 = st.clone();
            let loaded = tokio::task::spawn_blocking(move || {
                // If this fails, the first round tries again.
                let _ = st2.health.alert_state(&st2.db);
                st2.db.history::<Sample>(since)
            })
            .await;
            if let Ok(history) = loaded {
                match history {
                    Ok(h) => st.health.set_history(h),
                    Err(e) => tracing::warn!("can't read the dashboard history: {e}"),
                }
            }
            loop {
                tick(&st).await;
                st.health.next_round().await;
            }
        });
    }
    tokio::spawn(heartbeat(st.clone()));
    tokio::spawn(st.notifier.clone().run());
    tokio::spawn(async move {
        loop {
            let wait = secs_until_weekly(
                st.cfg.alerts.digest,
                &st.cfg.server.timezone,
                Timestamp::now(),
            );
            tokio::time::sleep(Duration::from_secs(wait)).await;
            let snap = st.health.latest();
            let msg = digest(&st, snap.as_deref(), &st.health.active(), super::now());
            st.notifier.send(msg);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TimeOfDay;
    use jiff::civil::Weekday;

    #[test]
    fn weekly_schedule() {
        let tz = TimeZone::get("Europe/Berlin").unwrap();
        let sun10 = WeeklyTime {
            weekday: Weekday::Sunday,
            time: TimeOfDay {
                hour: 10,
                minute: 0,
            },
        };
        // Friday 2026-11-06 12:00 CET → Sunday 10:00 CET: 46 hours.
        let now: Timestamp = "2026-11-06T11:00:00Z".parse().unwrap();
        assert_eq!(secs_until_weekly(sun10, &tz, now), 46 * 3600);
        // Sunday exactly at 10:00 → next week.
        let now: Timestamp = "2026-11-08T09:00:00Z".parse().unwrap();
        assert_eq!(secs_until_weekly(sun10, &tz, now), 7 * 86_400);
    }

    fn state(dir: &std::path::Path) -> super::super::AppState {
        let cfg = crate::config::Config::from_toml_str(&format!(
            "[server]\npublic_url = \"https://files.example.org\"\n[paths]\nstate_dir = \"{0}\"\ncache_dir = \"{0}\"\n",
            dir.display()
        ))
        .unwrap();
        let db = crate::db::Db::open(&dir.join("t.redb")).unwrap();
        let i18n = crate::i18n::I18n::builtin();
        super::super::AppState::new(cfg, i18n, db, &Default::default())
    }

    fn broken_pools(taken: i64) -> Snapshot {
        let mut s = Snapshot::empty(taken);
        s.pools = health::Probe::Failed("zpool: oops".into());
        s
    }

    #[test]
    fn watching_lasts_three_minutes() {
        let m = Monitor::default();
        let now = 1_793_964_000;
        assert!(!m.watched(now));
        m.watch(now);
        assert!(m.watched(now) && m.watched(now + 179));
        assert!(!m.watched(now + 180));
        // The clock was set back.
        assert!(!m.watched(now - 60));
    }

    #[test]
    fn early_snapshots_are_rare() {
        let now = 1_793_964_000;
        // (slow parts read, last early snapshot) → take one?
        for (slow, early, want) in [
            (None, 0, false),
            (Some(now - 10), 0, false),
            (Some(now - 59), 0, false),
            (Some(now - 60), 0, true),
            (Some(now - 299), 0, true),
            (Some(now - 299), now - 59, false),
            (Some(now - 299), now - 60, true),
        ] {
            assert_eq!(early_due(slow, early, now), want, "{slow:?} {early}");
        }
    }

    #[tokio::test]
    async fn a_look_at_old_data_wakes_the_monitor_once() {
        let m = Monitor::default();
        let soon = |ms| Duration::from_millis(ms);
        let now = super::super::now();
        let mut s = Snapshot::empty(now);
        m.set_latest(s.clone());
        m.watch(now);
        assert!(
            tokio::time::timeout(soon(50), m.next_round())
                .await
                .is_err()
        );
        s.slow_taken = now - 200;
        m.set_latest(s);
        m.watch(now);
        assert!(
            tokio::time::timeout(soon(5000), m.next_round())
                .await
                .is_ok()
        );
        // Still old (that reading failed, say): the next one comes in its time.
        m.watch(now);
        assert!(
            tokio::time::timeout(soon(50), m.next_round())
                .await
                .is_err()
        );
    }

    #[test]
    fn alert_state_is_read_once_and_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut st = state(dir.path());
        let t0 = 1_793_964_000;
        let changes = apply(&st, &broken_pools(t0)).unwrap();
        assert!(matches!(&changes[..], [Change::Fired(a)] if a.key == "probe:zpool"));
        // Memory answers from now on; the database only gets the changes.
        let none = BTreeMap::<String, Active>::new();
        let stored = st.db.alert_state::<Active, Baseline>().unwrap();
        assert!(stored.0.contains_key("probe:zpool"));
        st.db
            .put_alert_state::<_, Baseline, LogEntry>(&none, &BTreeMap::new(), &[])
            .unwrap();
        assert!(apply(&st, &broken_pools(t0 + 60)).unwrap().is_empty());
        st.db
            .put_alert_state::<_, _, LogEntry>(&stored.0, &stored.1, &[])
            .unwrap();
        // After a restart the stored alert isn't news, and it can resolve.
        st.health = Monitor::default();
        assert!(apply(&st, &broken_pools(t0 + 120)).unwrap().is_empty());
        assert_eq!(st.health.active().len(), 1);
        let changes = apply(&st, &Snapshot::empty(t0 + 180)).unwrap();
        assert!(matches!(&changes[..], [Change::Resolved(_)]));
        let stored = st.db.alert_state::<Active, Baseline>().unwrap();
        assert!(stored.0.is_empty() && st.health.active().is_empty());
    }

    #[test]
    fn early_snapshots_add_no_activity_reading() {
        let m = Monitor::default();
        let t0 = 1_793_964_000;
        for t in [0, 60, 65, 125] {
            m.record_activity(&Snapshot::empty(t0 + t));
        }
        let times: Vec<i64> = m.recent().iter().map(|(t, _)| t - t0).collect();
        assert_eq!(times, [0, 60, 125]);
        // A day later the first ones are gone, and a page's copy stays as it was.
        let page = m.recent();
        m.record_activity(&Snapshot::empty(t0 + RECENT_SECS + 60));
        assert_eq!(page.len(), 3);
        let times: Vec<i64> = m.recent().iter().map(|(t, _)| t - t0).collect();
        assert_eq!(times, [125, RECENT_SECS + 60]);
    }
}
