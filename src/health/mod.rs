//! Storage and host health for the admin dashboard and the alerts.
//!
//! The server takes a [`Snapshot`] every minute: ZFS pools and datasets (`zpool`/`zfs -j`,
//! readable by the service user), md arrays (`/proc/mdstat`), disks (`/sys/block`), the
//! host (/proc, /sys) and SMART data, which only root can read: `chestcraft collect` runs
//! from a timer as root and leaves it in `paths.smart_file`. Whatever the machine lacks is
//! [`Probe::Absent`] and left off the dashboard; nothing about one lab is built in.
//!
//! What can fail suddenly is read for every snapshot. What is expensive and moves slowly
//! (pool sizes, datasets, counts from the database) is kept in a [`Cache`] and read every
//! five minutes, or for every snapshot while somebody looks; [`Snapshot::slow_taken`] says
//! how old it is.

pub mod alerts;
pub mod cmd;
pub mod collect;
pub mod disks;
pub mod history;
pub mod host;
pub mod mdstat;
pub mod smart;
pub mod storage;
pub mod zfs;
pub mod zpool;

use crate::config::Config;
use crate::db::Db;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use storage::Kept;

/// Largest SMART file the server reads.
const MAX_SMART_FILE: u64 = 16 << 20;
/// An upload counts as running while it got a chunk within this many seconds.
const TRANSFER_ACTIVE_SECS: i64 = 600;

/// Data from one source: not on this machine, read, or failed to read.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", content = "data", rename_all = "lowercase")]
pub enum Probe<T> {
    Absent,
    Ok(T),
    Failed(String),
}

impl<T> Probe<T> {
    pub fn ok(&self) -> Option<&T> {
        match self {
            Probe::Ok(v) => Some(v),
            _ => None,
        }
    }

    pub fn failed(&self) -> Option<&str> {
        match self {
            Probe::Failed(e) => Some(e),
            _ => None,
        }
    }
}

/// State of the collector's SMART file.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum SmartFile {
    Missing,
    Ok { collected: i64 },
    Failed { message: String },
}

/// A dataset with its place in chestcraft: volumes on it and the trash it holds.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DatasetInfo {
    #[serde(flatten)]
    pub ds: zfs::Dataset,
    pub volumes: Vec<String>,
    /// Bytes in chestcraft trash folders on this dataset.
    pub trash: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct App {
    pub sessions: usize,
    pub transfers: usize,
    pub shares_active: usize,
    pub failed_logins_24h: usize,
    /// MCP tool calls by agents in the last 24 hours.
    pub agent_calls_24h: usize,
    /// Agent accounts, by name.
    pub agents: Vec<AgentActivity>,
    /// (account, role) for accounts whose role isn't in the config.
    pub missing_roles: Vec<(String, String)>,
    pub missing_shares: Vec<MissingShare>,
    /// The nightly state backup; None until the first one ran.
    pub backup: Option<crate::db::BackupStatus>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AgentActivity {
    pub name: String,
    pub role: String,
    pub disabled: bool,
    /// Newest use of any of its tokens (to the minute).
    pub last_call: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MissingShare {
    pub id: String,
    pub owner: String,
    pub volume: String,
    pub path: String,
}

/// The part of [`App`] that takes a walk through the database and the files.
#[derive(Debug, Clone, Default, PartialEq)]
struct AppCounts {
    transfers: usize,
    shares_active: usize,
    failed_logins_24h: usize,
    agent_calls_24h: usize,
    missing_shares: Vec<MissingShare>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Snapshot {
    pub taken: i64,
    /// When the oldest of the slow parts was read: pool sizes, datasets, the counts in
    /// `app`. At most a few minutes before `taken`.
    pub slow_taken: i64,
    pub pools: Probe<Vec<zpool::Pool>>,
    pub datasets: Probe<Vec<DatasetInfo>>,
    pub md: Probe<Vec<mdstat::Array>>,
    pub disks: Vec<disks::Disk>,
    pub smart: SmartFile,
    pub host: host::Host,
    pub app: App,
}

impl Snapshot {
    /// A snapshot with nothing in it (tests, and before the first reading).
    pub fn empty(taken: i64) -> Snapshot {
        Snapshot {
            taken,
            slow_taken: taken,
            pools: Probe::Absent,
            datasets: Probe::Absent,
            md: Probe::Absent,
            disks: Vec::new(),
            smart: SmartFile::Missing,
            host: host::Host::default(),
            app: App::default(),
        }
    }

    pub fn disk(&self, name: &str) -> Option<&disks::Disk> {
        self.disks.iter().find(|d| d.name == name)
    }
}

/// Where the machine's files are; tests point these at temp dirs.
#[derive(Debug, Clone)]
pub struct Roots {
    pub proc: std::path::PathBuf,
    pub sys: std::path::PathBuf,
    pub dev: std::path::PathBuf,
}

impl Default for Roots {
    fn default() -> Self {
        Roots {
            proc: "/proc".into(),
            sys: "/sys".into(),
            dev: "/dev".into(),
        }
    }
}

/// What the monitor keeps from one snapshot to the next.
#[derive(Debug, Default)]
pub struct Cache {
    pools: storage::Pools,
    datasets: storage::Datasets,
    local: Local,
}

/// The part of the [`Cache`] that the blocking half of [`gather`] uses.
#[derive(Debug, Default)]
struct Local {
    datasets: Option<Kept<Vec<DatasetInfo>>>,
    counts: Option<Kept<AppCounts>>,
    disks: disks::Known,
    smart: SmartCache,
    /// ARC (hits, misses) of the previous snapshot.
    arc: Option<(u64, u64)>,
}

/// Open the collector's file. A file that isn't a regular file owned by root is refused:
/// only the root collector may speak for the disks.
fn open_smart_file(
    path: &Path,
    require_root: bool,
) -> Result<Option<(std::fs::File, std::fs::Metadata)>, String> {
    use std::os::unix::fs::MetadataExt;
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || (require_root && meta.uid() != 0) {
        return Err(format!("{}: not a file written by root", path.display()));
    }
    Ok(Some((f, meta)))
}

fn parse_smart_file(path: &Path, f: std::fs::File) -> Result<smart::CollectFile, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    f.take(MAX_SMART_FILE)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let file: smart::CollectFile =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    if file.version != smart::FILE_VERSION {
        return Err(format!(
            "{}: format {} (this chestcraft reads {})",
            path.display(),
            file.version,
            smart::FILE_VERSION
        ));
    }
    Ok(file)
}

/// Read the collector's file; None when there is none.
pub fn read_smart_file(
    path: &Path,
    require_root: bool,
) -> Result<Option<smart::CollectFile>, String> {
    match open_smart_file(path, require_root)? {
        Some((f, _)) => parse_smart_file(path, f).map(Some),
        None => Ok(None),
    }
}

/// The collector's readings, parsed again only when the file changed (it does every half
/// hour).
#[derive(Debug, Default)]
struct SmartCache {
    /// Device, inode, size and modification time of the file `readings` came from.
    file: Option<(u64, u64, u64, i64, i64)>,
    readings: Option<smart::Readings>,
}

impl SmartCache {
    fn read(
        &mut self,
        path: &Path,
        require_root: bool,
    ) -> Result<Option<&smart::Readings>, String> {
        use std::os::unix::fs::MetadataExt;
        // Whatever goes wrong below, nothing old is left to answer with.
        let (file, readings) = (self.file.take(), self.readings.take());
        let Some((f, m)) = open_smart_file(path, require_root)? else {
            return Ok(None);
        };
        let id = Some((m.dev(), m.ino(), m.size(), m.mtime(), m.mtime_nsec()));
        self.readings = match readings {
            Some(r) if file == id => Some(r),
            _ => Some(smart::Readings::from(&parse_smart_file(path, f)?)),
        };
        self.file = id;
        Ok(self.readings.as_ref())
    }
}

/// Disks with bay labels, pool and md membership (vdevs and members get their disk too).
pub fn assemble_disks(
    found: Vec<disks::BlockDisk>,
    labels: &BTreeMap<String, String>,
    pools: &mut Probe<Vec<zpool::Pool>>,
    md: &mut Probe<Vec<mdstat::Array>>,
    mut resolve_path: impl FnMut(&str) -> Option<String>,
    mut parent: impl FnMut(&str) -> Option<String>,
) -> Vec<disks::Disk> {
    let mut roles: HashMap<String, Vec<disks::Role>> = HashMap::new();
    if let Probe::Ok(pools) = pools {
        for p in pools.iter_mut() {
            fn fill(
                v: &mut zpool::Vdev,
                f: &mut dyn FnMut(&str) -> Option<String>,
                out: &mut Vec<String>,
            ) {
                if v.is_leaf()
                    && let Some(path) = &v.path
                {
                    v.disk = f(path);
                    out.extend(v.disk.clone());
                }
                for c in &mut v.children {
                    fill(c, f, out);
                }
            }
            let mut members = Vec::new();
            for v in p.vdevs.iter_mut().chain(&mut p.spares).chain(&mut p.cache) {
                fill(v, &mut resolve_path, &mut members);
            }
            for d in members {
                roles
                    .entry(d)
                    .or_default()
                    .push(disks::Role::Pool(p.name.clone()));
            }
        }
    }
    if let Probe::Ok(arrays) = md {
        for a in arrays.iter_mut() {
            for m in &mut a.members {
                m.disk = parent(&m.dev);
                if let Some(d) = &m.disk {
                    roles
                        .entry(d.clone())
                        .or_default()
                        .push(disks::Role::Md(a.name.clone()));
                }
            }
        }
    }
    found
        .into_iter()
        .map(|b| {
            let mut r = roles.remove(&b.name).unwrap_or_default();
            r.sort();
            r.dedup();
            disks::Disk {
                label: b.serial.as_ref().and_then(|s| labels.get(s)).cloned(),
                roles: r,
                smart: None,
                smart_state: disks::SmartState::None,
                name: b.name,
                kind: b.kind,
                model: b.model,
                serial: b.serial,
                size: b.size,
            }
        })
        .collect()
}

/// Attach the collector's readings to the disks (by serial, else by device name).
pub fn attach_smart(
    disks: &mut [disks::Disk],
    readings: &smart::Readings,
    labels: &BTreeMap<String, String>,
) {
    for d in disks.iter_mut() {
        let all = &readings.disks;
        let Some(r) = all
            .iter()
            .find(|r| r.serial.is_some() && r.serial == d.serial)
            .or_else(|| {
                all.iter()
                    .find(|r| r.device == d.name && (r.serial.is_none() || d.serial.is_none()))
            })
        else {
            continue;
        };
        // Matched by device name, but the reading is of another disk (names moved).
        if let (Some(have), Some(read)) =
            (&d.serial, r.smart.as_ref().and_then(|s| s.serial.as_ref()))
            && have != read
        {
            continue;
        }
        d.smart_state = r.state.clone();
        if let Some(s) = &r.smart {
            if d.serial.is_none() {
                d.serial = s.serial.clone();
                d.label = d.serial.as_ref().and_then(|s| labels.get(s)).cloned();
            }
            if let Some(m) = &s.model {
                d.model = m.clone();
            }
        }
        d.smart = r.smart.clone();
    }
}

/// Which datasets hold which volumes, and how much trash sits on each.
pub fn dataset_info(cfg: &Config, db: &Db, datasets: Vec<zfs::Dataset>) -> Vec<DatasetInfo> {
    let by_mount = |p: &Path| -> Option<usize> {
        datasets
            .iter()
            .enumerate()
            .filter_map(|(i, d)| {
                let m = Path::new(d.mountpoint.as_deref()?);
                p.starts_with(m).then_some((i, m.as_os_str().len()))
            })
            .max_by_key(|(_, len)| *len)
            .map(|(i, _)| i)
    };
    let mut volumes: Vec<Vec<String>> = vec![Vec::new(); datasets.len()];
    for v in cfg.volumes.values() {
        if let Some(i) = by_mount(&v.path) {
            volumes[i].push(v.name.clone());
        }
    }
    let mut trash = vec![0u64; datasets.len()];
    for item in db.trash_items().unwrap_or_default() {
        let Some(v) = cfg.volumes.get(&item.volume) else {
            continue;
        };
        if let Some(i) = by_mount(&v.path.join(&item.fs_root)) {
            trash[i] += item.size;
        }
    }
    datasets
        .into_iter()
        .zip(volumes)
        .zip(trash)
        .map(|((ds, volumes), trash)| DatasetInfo { ds, volumes, trash })
        .collect()
}

/// Accounts, sessions and the nightly backup from the database, and `counts`.
fn app_stats(cfg: &Config, db: &Db, counts: AppCounts) -> App {
    let mut app = App {
        transfers: counts.transfers,
        shares_active: counts.shares_active,
        failed_logins_24h: counts.failed_logins_24h,
        agent_calls_24h: counts.agent_calls_24h,
        missing_shares: counts.missing_shares,
        ..App::default()
    };
    if let Ok(users) = db.users() {
        let tokens = db.agent_tokens().unwrap_or_default();
        for u in users {
            if u.is_agent() {
                let key = crate::db::User::key(&u.name);
                app.agents.push(AgentActivity {
                    name: u.name.clone(),
                    role: u.role.clone(),
                    disabled: u.disabled,
                    last_call: tokens
                        .iter()
                        .filter(|(_, t)| t.agent == key)
                        .filter_map(|(_, t)| t.last_used)
                        .max(),
                });
            }
            if u.role != crate::auth::perm::ADMIN_ROLE && !cfg.roles.contains_key(&u.role) {
                app.missing_roles.push((u.name, u.role));
            }
        }
        app.agents.sort_by_key(|a| a.name.to_lowercase());
    }
    app.backup = db.backup_status().ok().flatten();
    app.sessions = db.session_count().unwrap_or(0) as usize;
    app
}

/// Transfers, the last day's sign-ins and agent calls (a scan of the audit log) and the
/// shares (each one's target is looked up).
fn app_counts(
    cfg: &Config,
    db: &Db,
    vols: &crate::fs::volume::Volumes,
    now: i64,
) -> Result<AppCounts, crate::db::DbError> {
    let mut out = AppCounts {
        transfers: db
            .uploads()?
            .iter()
            .filter(|u| now - u.touched < TRANSFER_ACTIVE_SECS)
            .count(),
        ..AppCounts::default()
    };
    for e in db.audit_since(now - 86_400)? {
        if e.action == "login_failed" || e.action == "webdav_login_failed" {
            out.failed_logins_24h += 1;
        }
        if e.actor.starts_with("agent:") && e.action.starts_with("mcp_") {
            out.agent_calls_24h += 1;
        }
    }
    for share in db.shares()? {
        if share.revoked.is_some() || share.expires.is_some_and(|t| t <= now) {
            continue;
        }
        match crate::shares::status(cfg, vols, db, &share, now) {
            Ok((crate::shares::Status::Active, _)) => out.shares_active += 1,
            Ok((crate::shares::Status::Missing, owner)) => out.missing_shares.push(MissingShare {
                id: share.id.clone(),
                owner: owner.map(|u| u.name).unwrap_or(share.owner.clone()),
                volume: share.volume.clone(),
                path: share.path.clone(),
            }),
            _ => {}
        }
    }
    Ok(out)
}

fn read_md(proc: &Path) -> Probe<Vec<mdstat::Array>> {
    match std::fs::read_to_string(proc.join("mdstat")) {
        Ok(text) => {
            let arrays = mdstat::parse(&text);
            if arrays.is_empty() {
                Probe::Absent
            } else {
                Probe::Ok(arrays)
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Probe::Absent,
        Err(e) => Probe::Failed(format!("/proc/mdstat: {e}")),
    }
}

/// Everything the dashboard shows. While `watched`, all of it is read now, else the slow
/// parts may come from `cache`.
pub async fn gather(
    cfg: &Arc<Config>,
    db: &Arc<Db>,
    vols: &crate::fs::volume::Volumes,
    roots: &Roots,
    tools: &impl storage::Tools,
    cache: &mut Cache,
    watched: bool,
) -> Snapshot {
    let now = tools.now();
    let local = &mut cache.local;
    // `None` datasets: the kept ones still do.
    let (mut pools, datasets) = if tools.has_zfs(&roots.sys) {
        let due = storage::datasets_due(local.datasets.as_ref(), &cfg.alerts, watched, now);
        let pools = cache.pools.read(tools, watched, now);
        let datasets = async {
            match due {
                true => Some(cache.datasets.read(tools).await),
                false => None,
            }
        };
        tokio::join!(pools, datasets)
    } else {
        (Probe::Absent, Some(Probe::Absent))
    };
    let usage_at = pools.ok().and_then(|_| cache.pools.usage_at());
    let (cfg, db, vols, roots) = (cfg.clone(), db.clone(), vols.clone(), roots.clone());
    let mut local2 = std::mem::take(local);
    let blocking = tokio::task::spawn_blocking(move || {
        let local = &mut local2;
        let mut md = read_md(&roots.proc);
        let found = local.disks.disks(&roots.sys, &roots.dev, now);
        let known = std::cell::RefCell::new(&mut local.disks);
        let mut disks = assemble_disks(
            found,
            &cfg.disks,
            &mut pools,
            &mut md,
            |p| known.borrow_mut().disk_of_path(&roots.sys, p),
            |b| known.borrow_mut().parent_disk(&roots.sys, b),
        );
        let smart = match local.smart.read(&cfg.paths.smart_file, true) {
            Ok(Some(readings)) => {
                attach_smart(&mut disks, readings, &cfg.disks);
                SmartFile::Ok {
                    collected: readings.collected,
                }
            }
            Ok(None) => SmartFile::Missing,
            Err(message) => SmartFile::Failed { message },
        };
        let datasets = match datasets {
            Some(Probe::Ok(d)) => {
                let value = dataset_info(&cfg, &db, d);
                local.datasets = Some(Kept {
                    at: now,
                    value: value.clone(),
                });
                Probe::Ok(value)
            }
            Some(Probe::Absent) => {
                local.datasets = None;
                Probe::Absent
            }
            // Tried again for the next snapshot.
            Some(Probe::Failed(e)) => {
                local.datasets = None;
                Probe::Failed(e)
            }
            None => local
                .datasets
                .as_ref()
                .map_or(Probe::Absent, |k| Probe::Ok(k.value.clone())),
        };
        let mut host = host::read(&roots.proc, &roots.sys, local.arc);
        if let Some(a) = host.arc {
            local.arc = Some((a.hits, a.misses));
        }
        let names: Vec<&str> = disks.iter().map(|d| d.name.as_str()).collect();
        host.counters.disk = host::disk_bytes(&roots.proc, &names);
        if storage::slow_due(local.counts.as_ref(), watched, now) {
            match app_counts(&cfg, &db, &vols, now) {
                Ok(value) => local.counts = Some(Kept { at: now, value }),
                // The old ones stay, and the next snapshot tries again.
                Err(e) => tracing::warn!("can't count shares and sign-ins: {e}"),
            }
        }
        let counts = local.counts.as_ref();
        let slow_taken = [
            usage_at,
            local.datasets.as_ref().map(|k| k.at),
            counts.map(|k| k.at),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(now);
        let snap = Snapshot {
            taken: now,
            slow_taken,
            pools,
            datasets,
            md,
            disks,
            smart,
            host,
            app: app_stats(
                &cfg,
                &db,
                counts.map(|k| k.value.clone()).unwrap_or_default(),
            ),
        };
        (snap, local2)
    })
    .await;
    match blocking {
        Ok((snap, l)) => {
            *local = l;
            snap
        }
        Err(_) => {
            tracing::error!("reading the machine's health crashed");
            Snapshot::empty(now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(name: &str, serial: &str, kind: disks::Kind) -> disks::BlockDisk {
        disks::BlockDisk {
            name: name.into(),
            kind,
            model: "M".into(),
            serial: Some(serial.into()),
            size: 1,
        }
    }

    #[test]
    fn membership_labels_and_smart() {
        let fixture = |n: &str| {
            std::fs::read(format!("{}/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap()
        };
        let mut pools = Probe::Ok(
            zpool::parse(
                &fixture("zpool-status-raidz1.json"),
                &fixture("zpool-list.json"),
            )
            .unwrap(),
        );
        let mut md = Probe::Ok(mdstat::parse(
            "md0 : active raid1 nvme1n1p2[1] nvme0n1p2[0]\n      1 blocks [2/2] [UU]\n",
        ));
        let leaf_paths: Vec<String> = pools.ok().unwrap()[0].vdevs[0]
            .children
            .iter()
            .map(|v| v.path.clone().unwrap())
            .collect();
        let found = vec![
            block("sda", "WD-WMEXAMPLE0001", disks::Kind::Hdd),
            block("sdb", "S2", disks::Kind::Hdd),
            block("sdc", "S3", disks::Kind::Hdd),
            block("sdd", "S4", disks::Kind::Hdd),
            block("nvme0n1", "NVEXAMPLE0003", disks::Kind::Nvme),
            block("nvme1n1", "N2", disks::Kind::Nvme),
            block("sde", "USB1", disks::Kind::Hdd),
        ];
        let labels = BTreeMap::from([("S2".to_string(), "Bay 2".to_string())]);
        let names = ["sda", "sdb", "sdc", "sdd"];
        let mut disks = assemble_disks(
            found,
            &labels,
            &mut pools,
            &mut md,
            |p| {
                leaf_paths
                    .iter()
                    .position(|l| l == p)
                    .map(|i| names[i].to_string())
            },
            |b| Some(b.trim_end_matches("p2").to_string()),
        );
        assert_eq!(disks[0].roles, [disks::Role::Pool("tank".into())]);
        assert_eq!(disks[1].label.as_deref(), Some("Bay 2"));
        assert_eq!(disks[4].roles, [disks::Role::Md("md0".into())]);
        assert!(disks[6].roles.is_empty());
        assert_eq!(
            pools.ok().unwrap()[0].vdevs[0].children[3].disk.as_deref(),
            Some("sdd")
        );
        assert_eq!(
            md.ok().unwrap()[0].members[0].disk.as_deref(),
            Some("nvme1n1")
        );

        let json = |n: &str| serde_json::from_slice(&fixture(n)).unwrap();
        let file = smart::CollectFile {
            version: smart::FILE_VERSION,
            collected: 5000,
            disks: vec![
                smart::CollectedDisk {
                    device: "sdz".into(),
                    serial: Some("WD-WMEXAMPLE0001".into()),
                    checked: 4000,
                    standby: true,
                    error: None,
                    smartctl: Some(json("smartctl-ata.json")),
                },
                smart::CollectedDisk {
                    device: "nvme0n1".into(),
                    serial: None,
                    checked: 5000,
                    standby: false,
                    error: None,
                    smartctl: Some(json("smartctl-nvme.json")),
                },
                smart::CollectedDisk {
                    device: "sdb".into(),
                    serial: Some("S2".into()),
                    checked: 5000,
                    standby: false,
                    error: Some("smartctl didn't answer".into()),
                    smartctl: None,
                },
                // Named like sdc, but the reading belongs to another disk.
                smart::CollectedDisk {
                    device: "sdc".into(),
                    serial: None,
                    checked: 5000,
                    standby: false,
                    error: None,
                    smartctl: Some(json("smartctl-ata-failing.json")),
                },
            ],
        };
        attach_smart(&mut disks, &smart::Readings::from(&file), &labels);
        // Matched by serial although the device name changed; asleep.
        assert_eq!(disks[0].smart_state, disks::SmartState::Standby);
        assert_eq!(disks[0].smart.as_ref().unwrap().checked, 4000);
        assert_eq!(disks[0].model, "WDC WD30EFRX-68AX9N0");
        assert!(matches!(
            disks[1].smart_state,
            disks::SmartState::Error { .. }
        ));
        // Matched by device name; the reading's serial agrees.
        assert_eq!(disks[4].smart_state, disks::SmartState::Ok);
        assert_eq!(disks[2].smart_state, disks::SmartState::None);
        assert_eq!(disks[6].smart_state, disks::SmartState::None);
    }

    #[tokio::test]
    async fn gather_reads_this_machine() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::from_toml_str(&format!(
            "[server]\npublic_url = \"https://files.example.org\"\n[paths]\nsmart_file = \"{}/smart.json\"\n",
            dir.path().display()
        ))
        .unwrap();
        let db = std::sync::Arc::new(Db::open(&dir.path().join("t.redb")).unwrap());
        let vols = crate::fs::volume::Volumes::open(&cfg);
        let mut cache = Cache::default();
        let s = gather(
            &Arc::new(cfg),
            &db,
            &vols,
            &Roots::default(),
            &storage::System,
            &mut cache,
            false,
        )
        .await;
        assert!(s.host.uptime_secs.is_some() && s.host.root_fs.is_some());
        assert_eq!(s.smart, SmartFile::Missing);
        assert!(s.disks.iter().all(|d| d.smart.is_none()));
    }

    #[test]
    fn smart_file_must_belong_to_root() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("smart.json");
        assert_eq!(read_smart_file(&p, true).unwrap(), None);
        let file = smart::CollectFile {
            version: smart::FILE_VERSION,
            collected: 1,
            disks: vec![],
        };
        std::fs::write(&p, serde_json::to_vec(&file).unwrap()).unwrap();
        assert!(read_smart_file(&p, true).unwrap_err().contains("root"));
        assert_eq!(read_smart_file(&p, false).unwrap(), Some(file));
        std::fs::write(&p, br#"{"version":99,"collected":1,"disks":[]}"#).unwrap();
        assert!(
            read_smart_file(&p, false)
                .unwrap_err()
                .contains("format 99")
        );
    }

    #[test]
    fn smart_file_is_parsed_when_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("smart.json");
        let write = |collected: i64| {
            let tmp = dir.path().join("tmp");
            let file = format!(r#"{{"version":1,"collected":{collected},"disks":[]}}"#);
            std::fs::write(&tmp, file).unwrap();
            std::fs::rename(&tmp, &p).unwrap();
        };
        let mut c = SmartCache::default();
        assert_eq!(c.read(&p, false), Ok(None));
        write(1);
        assert_eq!(c.read(&p, false).unwrap().unwrap().collected, 1);
        // The same file isn't parsed again.
        c.readings.as_mut().unwrap().collected = 7;
        assert_eq!(c.read(&p, false).unwrap().unwrap().collected, 7);
        write(2);
        assert_eq!(c.read(&p, false).unwrap().unwrap().collected, 2);
        // Kept readings never hide a file that is gone, broken or not root's.
        assert!(c.read(&p, true).unwrap_err().contains("root"));
        std::fs::write(&p, "{").unwrap();
        assert!(c.read(&p, false).is_err());
        std::fs::remove_file(&p).unwrap();
        assert_eq!(c.read(&p, false), Ok(None));
    }

    #[tokio::test]
    async fn slow_parts_are_kept_between_snapshots() {
        let t0 = 1_793_964_000;
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("files")).unwrap();
        let cfg = Config::from_toml_str(&format!(
            "[server]\npublic_url = \"https://files.example.org\"\n[paths]\nsmart_file = \"{0}/smart.json\"\n[volumes.Test]\npath = \"{0}/files\"\n",
            dir.path().display()
        ))
        .unwrap();
        let cfg = Arc::new(cfg);
        let db = Arc::new(Db::open(&dir.path().join("t.redb")).unwrap());
        let vols = crate::fs::volume::Volumes::open(&cfg);
        let roots = Roots::default();
        let f = storage::fake::Fake::new(t0);
        let mut cache = Cache::default();
        let login_failed = || {
            // The audit log's keys are real time, so the counts below see it at any `now`.
            db.audit(&crate::db::AuditEvent {
                time: t0,
                actor: "anon".into(),
                ip: "192.0.2.1".into(),
                action: "login_failed".into(),
                target: String::new(),
                detail: String::new(),
            })
            .unwrap();
        };
        login_failed();
        let mut take =
            async |watched: bool| gather(&cfg, &db, &vols, &roots, &f, &mut cache, watched).await;

        let first = take(false).await;
        assert_eq!((first.taken, first.slow_taken), (t0, t0));
        assert_eq!(first.app.failed_logins_24h, 1);
        assert_eq!(first.datasets.ok().unwrap().len(), 15);
        assert_eq!(f.took(), ["list", "snapshots", "status", "usage"]);

        // Four quiet minutes: only the pool status is read.
        login_failed();
        for i in 1..5 {
            f.later(60);
            let s = take(false).await;
            assert_eq!((s.taken, s.slow_taken), (t0 + i * 60, t0));
            assert_eq!(s.datasets, first.datasets);
            assert_eq!(s.pools, first.pools);
            assert_eq!(s.app.failed_logins_24h, 1);
            assert_eq!(f.took(), ["status"]);
        }
        // The fifth minute, and every minute while watched.
        for (secs, watched) in [(60, false), (20, true), (60, true)] {
            f.later(secs);
            let s = take(watched).await;
            assert_eq!(s.slow_taken, s.taken);
            assert_eq!(s.app.failed_logins_24h, 2);
            assert_eq!(f.took(), ["list", "status", "usage"]);
        }

        // A failure shows at once and is tried again every minute until it works.
        f.later(300);
        f.fail(&["list"]);
        for _ in 0..2 {
            let s = take(false).await;
            assert!(s.datasets.failed().unwrap().contains("suspended"));
            assert!(f.took().contains(&"list"));
            f.later(60);
        }
        f.fail(&[]);
        assert_eq!(take(false).await.datasets, first.datasets);
        assert!(f.took().contains(&"list"));
    }
}
