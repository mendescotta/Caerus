//! Report-only restart check after a package transaction (modelled on
//! Shelly-ALPM's restart check). Before the command the helper records, for
//! every live process, the shared objects it has mapped; afterwards it reports
//! the processes whose libraries were replaced or removed, the runit services
//! they belong to and whether the running kernel's modules are gone. Nothing
//! is ever restarted here. Std only: it must stay dependency-free.
//!
//! The check can never fail or delay a transaction for long: both phases run
//! under a time and memory budget and report "incomplete" when it is
//! exceeded (a lookup hung on a dead network filesystem is abandoned).
//!
//! Every filesystem root is a field of [`Environment`], so the logic is tested
//! against temp-dir fixtures instead of the real `/proc`.
use super::progress::{valid_service_dir, valid_service_name, Restart};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Most unmapped processes named individually; the rest are not reported.
pub const MAX_PROGRAMS: usize = 200;
/// Upper bound on processes recorded, so a fork bomb cannot exhaust memory.
const MAX_PROCESSES: usize = 32_768;
/// A `maps` file larger than this is truncated (still parsed line-wise).
const MAX_MAPS_BYTES: u64 = 4 * 1024 * 1024;
/// Estimated bookkeeping bytes per recorded library besides its path.
const LIB_OVERHEAD: usize = 96;
/// How far up the parent chain a process is matched to a supervised service.
const MAX_ANCESTORS: usize = 16;
const PF_KTHREAD: u64 = 0x0020_0000;
/// First uid of ordinary (graphical-session) users; only the viewer's own
/// processes are reported as the session.
const FIRST_USER_UID: u32 = 1000;
const MANAGER_RUNIT: &str = "runit";
/// A service from a runit directory that is not the one runsvdir supervises.
const MANAGER_RUNIT_INACTIVE: &str = "runit-inactive";

/// Budget for one phase (snapshot or comparison).
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub time: Duration,
    /// Approximate memory for the recorded libraries.
    pub bytes: usize,
    /// Counts scans still running (0 or 1). A scan stuck in the kernel is
    /// never killed, so while one lingers no new scan is started.
    pub gate: &'static AtomicUsize,
}

/// The helper's process-wide scan gate.
static SCAN_GATE: AtomicUsize = AtomicUsize::new(0);

impl Limits {
    pub const DEFAULT: Self = Self {
        time: Duration::from_secs(4),
        bytes: 64 * 1024 * 1024,
        gate: &SCAN_GATE,
    };
}

/// Verbs that install, upgrade or remove packages through xbps or apk.
pub fn is_tracked_verb(verb: &str) -> bool {
    matches!(
        verb,
        "INSTALL"
            | "UPGRADE"
            | "UPDATE"
            | "REINSTALL"
            | "REMOVE"
            | "PURGE"
            | "INSTALL_FORCE"
            | "REMOVE_FORCE"
            | "PURGE_FORCE"
            | "ORPHANS"
            | "REMOVE_ORPHANS"
    )
}

/// One file-backed mapping parsed from a `/proc/<pid>/maps` line.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mapping {
    pub path: String,
    /// `major:minor` exactly as the kernel prints it.
    pub dev: String,
    pub inode: u64,
    pub deleted: bool,
}

/// Paths of shared objects: `libfoo.so`, `libfoo.so.1.2`.
fn is_shared_object(path: &str) -> bool {
    path.ends_with(".so") || path.contains(".so.")
}

/// A maps line is `address perms offset dev inode [path]`; the path may
/// contain spaces and may carry a ` (deleted)` suffix. Only file-backed
/// shared-object mappings are returned.
#[cfg(test)]
fn parse_maps_line(line: &str) -> Option<Mapping> {
    parse_mapping(line, true)
}

/// Any file-backed mapping, whatever its name: a hook may have renamed the
/// library a process still maps (`libx.so` -> `libx.old`).
fn parse_mapping(line: &str, shared_objects_only: bool) -> Option<Mapping> {
    let mut rest = line;
    let mut fields = [""; 5];
    for field in &mut fields {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        (*field, rest) = rest.split_at(end);
    }
    let path = rest.trim();
    let [_, _, _, dev, inode] = fields;
    let inode: u64 = inode.parse().ok()?;
    if inode == 0 || !path.starts_with('/') {
        return None;
    }
    let (path, deleted) = match path.strip_suffix(" (deleted)") {
        Some(p) => (p, true),
        None => (path, false),
    };
    if (shared_objects_only && !is_shared_object(path))
        || path.starts_with("/memfd:")
        || path.starts_with("/dev/")
    {
        return None;
    }
    Some(Mapping {
        path: path.to_owned(),
        dev: dev.to_owned(),
        inode,
        deleted,
    })
}

fn parse_maps(text: &str, shared_objects_only: bool) -> Vec<Mapping> {
    text.lines()
        .filter_map(|l| parse_mapping(l, shared_objects_only))
        .collect()
}

/// Whether a maps `major:minor` (hex) names the device behind `st_dev`.
/// Anonymous devices (major 0: btrfs subvolumes, overlay and the like) show
/// there differently from `stat`, so they are accepted on the inode alone.
fn dev_matches(maps_dev: &str, st_dev: u64) -> bool {
    let Some((major, minor)) = maps_dev.split_once(':') else {
        return false;
    };
    let (Ok(major), Ok(minor)) = (
        u64::from_str_radix(major, 16),
        u64::from_str_radix(minor, 16),
    ) else {
        return false;
    };
    // glibc's gnu_dev_major / gnu_dev_minor.
    let st_major = ((st_dev >> 8) & 0xfff) | ((st_dev >> 32) & !0xfff);
    let st_minor = (st_dev & 0xff) | ((st_dev >> 12) & !0xff);
    major == 0 || (major, minor) == (st_major, st_minor)
}

/// The fields of `/proc/<pid>/stat` the check needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcStat {
    pub comm: String,
    pub ppid: u32,
    /// Session id (equal to the pid for a session leader).
    pub sid: u32,
    pub flags: u64,
    pub start: u64,
}

/// `pid (comm) state ppid pgrp session tty tpgid flags ... starttime ...`.
/// `comm` may itself contain spaces and parentheses, so split at the last `)`.
pub fn parse_stat(text: &str) -> Option<ProcStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let comm = text.get(open + 1..close)?;
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    Some(ProcStat {
        comm: comm.to_owned(),
        ppid: rest.get(1)?.parse().ok()?,
        sid: rest.get(3)?.parse().ok()?,
        flags: rest.get(6)?.parse().ok()?,
        start: rest.get(19)?.parse().ok()?,
    })
}

/// The real uid from a `/proc/<pid>/status` file.
pub fn parse_uid(status: &str) -> Option<u32> {
    status
        .lines()
        .find_map(|l| l.strip_prefix("Uid:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Replaces control characters and bounds the length so a process name can
/// neither break the line protocol nor flood the GUI.
pub fn sanitize_comm(comm: &str) -> String {
    let clean: String = comm
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(32)
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "?".to_owned()
    } else {
        clean.to_owned()
    }
}

/// Where the check looks; the real system paths or a test fixture.
#[derive(Clone)]
pub struct Environment {
    pub proc_root: PathBuf,
    /// The filesystem root mapped paths are looked up in (`/`). `maps` shows
    /// paths relative to the reader's root, which is the helper's.
    pub fs_root: PathBuf,
    /// runit service directories (`<dir>/<svc>/supervise/pid`), the one
    /// runsvdir supervises first; the first that exists is the active one.
    pub service_dirs: Vec<PathBuf>,
    pub modules_dirs: Vec<PathBuf>,
    /// The running kernel's release (`uname -r`).
    pub release: Option<String>,
    /// The helper's own process, which is never reported.
    pub self_pid: u32,
    /// Largest `maps` file read; beyond it the scan is marked incomplete.
    pub max_maps_bytes: u64,
    /// Replaces the kernel-modules lookup (tests inject a blocking one).
    pub kernel_probe: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// The user who started the helper through `pkexec` (`PKEXEC_UID`): the
    /// only one whose processes count as "your session". `None` when unknown.
    pub viewer_uid: Option<u32>,
}

/// Whether the running kernel's module directory exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Modules {
    Present,
    Absent,
    /// A lookup failed for a reason other than "not there".
    Unknown,
}

/// A looked-up file identity or why there is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stat {
    /// `(st_dev, st_ino)`.
    Id(u64, u64),
    Missing,
    /// Unreadable for another reason; never reported as a replacement.
    Unknown,
}

/// What the ancestry walk needs to know about a process.
#[derive(Clone, Debug)]
struct Meta {
    stat: ProcStat,
    uid: u32,
}

impl Environment {
    pub fn system() -> Self {
        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .ok()
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty() && !r.contains('/'));
        Self {
            proc_root: "/proc".into(),
            fs_root: "/".into(),
            // Void runs runsvdir on /run/runit/runsvdir/current; /var/service
            // and /etc/runit/runsvdir/current are fallbacks for other layouts.
            service_dirs: vec![
                "/run/runit/runsvdir/current".into(),
                "/var/service".into(),
                "/etc/runit/runsvdir/current".into(),
            ],
            modules_dirs: vec!["/usr/lib/modules".into(), "/lib/modules".into()],
            release,
            self_pid: std::process::id(),
            max_maps_bytes: MAX_MAPS_BYTES,
            kernel_probe: None,
            viewer_uid: std::env::var("PKEXEC_UID")
                .ok()
                .and_then(|v| v.parse().ok()),
        }
    }

    fn kernel_modules(&self) -> Modules {
        if let Some(probe) = &self.kernel_probe {
            return if probe() {
                Modules::Present
            } else {
                Modules::Absent
            };
        }
        let Some(release) = self.release.as_deref() else {
            return Modules::Absent;
        };
        let mut unknown = false;
        for dir in &self.modules_dirs {
            match std::fs::metadata(dir.join(release)) {
                Ok(meta) if meta.is_dir() => return Modules::Present,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                    ) => {}
                Err(_) => unknown = true,
            }
        }
        if unknown {
            Modules::Unknown
        } else {
            Modules::Absent
        }
    }

    /// At most `max` bytes. A longer file is cut back to its last complete
    /// line and flagged, so a partial record is never parsed.
    fn read_limited(path: &Path, max: u64) -> Option<(String, bool)> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(max.saturating_add(1))
            .read_to_end(&mut bytes)
            .ok()?;
        let truncated = bytes.len() as u64 > max;
        if truncated {
            bytes.truncate(usize::try_from(max).unwrap_or(usize::MAX));
            let keep = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            bytes.truncate(keep);
        }
        Some((String::from_utf8_lossy(&bytes).into_owned(), truncated))
    }

    /// The process ids found, and whether the enumeration was complete.
    fn pids(&self) -> (Vec<u32>, bool) {
        let Ok(dir) = std::fs::read_dir(&self.proc_root) else {
            return (Vec::new(), false);
        };
        let mut complete = true;
        let mut pids = Vec::new();
        for entry in dir {
            match entry {
                Ok(e) => pids.extend(e.file_name().to_str().and_then(|n| n.parse::<u32>().ok())),
                Err(_) => complete = false,
            }
        }
        pids.sort_unstable();
        (pids, complete)
    }

    fn proc_file(&self, pid: u32, name: &str) -> Option<(String, bool)> {
        Self::read_limited(
            &self.proc_root.join(pid.to_string()).join(name),
            self.max_maps_bytes,
        )
    }

    fn stat(&self, pid: u32) -> Option<ProcStat> {
        parse_stat(&self.proc_file(pid, "stat")?.0)
    }

    /// The mappings and whether the file was too large to read whole.
    fn maps(&self, pid: u32, shared_objects_only: bool) -> Option<(Vec<Mapping>, bool)> {
        let (text, truncated) = self.proc_file(pid, "maps")?;
        Some((parse_maps(&text, shared_objects_only), truncated))
    }

    fn uid(&self, pid: u32) -> Option<u32> {
        parse_uid(&self.proc_file(pid, "status")?.0)
    }

    fn meta(&self, pid: u32) -> Option<Meta> {
        Some(Meta {
            stat: self.stat(pid)?,
            uid: self.uid(pid)?,
        })
    }

    /// `(st_dev, st_ino)` of `path` as the helper sees it, which is how
    /// `maps` renders it (also for chrooted processes).
    fn lookup(&self, path: &str) -> Stat {
        let relative = Path::new(path.trim_start_matches('/'));
        if relative
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Stat::Unknown;
        }
        match std::fs::metadata(self.fs_root.join(relative)) {
            Ok(meta) => Stat::Id(meta.dev(), meta.ino()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stat::Missing,
            Err(_) => Stat::Unknown,
        }
    }
}

/// Memoizes lookups: the same few libraries are mapped by most processes.
struct LookupCache<'a> {
    env: &'a Environment,
    seen: HashMap<String, Stat>,
}

impl<'a> LookupCache<'a> {
    fn new(env: &'a Environment) -> Self {
        Self {
            env,
            seen: HashMap::new(),
        }
    }

    fn get(&mut self, path: &str) -> Stat {
        if let Some(stat) = self.seen.get(path) {
            return *stat;
        }
        let stat = self.env.lookup(path);
        self.seen.insert(path.to_owned(), stat);
        stat
    }
}

/// A library recorded before the transaction.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Lib {
    path: String,
    /// Identity from the `maps` line.
    dev: String,
    inode: u64,
    /// `(st_dev, st_ino)` of the path when it was recorded, only if that
    /// lookup matched the mapping. `None` (chroot oddity, already missing)
    /// means the file cannot be compared later, only the kernel's
    /// `(deleted)` mark can flag it.
    id: Option<(u64, u64)>,
}

#[derive(Clone)]
struct ProcSnapshot {
    /// Distinguishes a process from a later one that reused its pid.
    start: u64,
    libs: BTreeSet<Lib>,
}

/// The state captured before a transaction.
#[derive(Clone)]
pub struct Snapshot {
    procs: BTreeMap<u32, ProcSnapshot>,
    kernel_modules_present: bool,
    /// The time or memory budget ran out, so processes are missing.
    incomplete: bool,
}

/// Frees the scan gate when the worker ends, however it ends.
struct GateRelease(&'static AtomicUsize);

impl Drop for GateRelease {
    fn drop(&mut self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

/// Runs `work` on a worker thread and abandons it after `time` plus a grace
/// period: a lookup stuck on a hung network filesystem cannot be interrupted,
/// but it must not hold the transaction's answer back. `None` (never a panic)
/// when the scan did not finish, could not start, or an earlier abandoned
/// scan is still running. The fallbacks of callers do no I/O.
fn bounded<T: Send + 'static>(
    limits: Limits,
    work: impl FnOnce(Instant) -> T + Send + 'static,
) -> Option<T> {
    if limits
        .gate
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return None;
    }
    let release = GateRelease(limits.gate);
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("caerus-restart-scan".into())
        .spawn(move || {
            let _release = release;
            // A closed channel drops the result at once.
            let _ = tx.send(work(Instant::now() + limits.time));
        })
        .ok()?;
    rx.recv_timeout(limits.time + Duration::from_secs(1)).ok()
}

pub fn take_snapshot(env: &Environment, limits: Limits) -> Snapshot {
    let worker_env = env.clone();
    bounded(limits, move |deadline| {
        snapshot_until(&worker_env, deadline, limits.bytes)
    })
    .unwrap_or_else(|| Snapshot {
        procs: BTreeMap::new(),
        kernel_modules_present: false,
        incomplete: true,
    })
}

fn snapshot_until(env: &Environment, deadline: Instant, max_bytes: usize) -> Snapshot {
    let mut procs = BTreeMap::new();
    let mut cache = LookupCache::new(env);
    let mut bytes = 0usize;
    let mut incomplete = false;
    let (pids, enumerated) = env.pids();
    incomplete |= !enumerated;
    for pid in pids {
        if pid == env.self_pid {
            continue;
        }
        if procs.len() >= MAX_PROCESSES || Instant::now() >= deadline {
            incomplete = true;
            break;
        }
        // Any read failing means the process vanished or is not ours to see.
        let Some(stat) = env.stat(pid) else { continue };
        if stat.flags & PF_KTHREAD != 0 {
            continue;
        }
        let Some((maps, truncated)) = env.maps(pid, true) else {
            continue;
        };
        incomplete |= truncated;
        // A mapping that is already deleted is not a change we caused.
        let mut libs = BTreeSet::new();
        for m in maps.into_iter().filter(|m| !m.deleted) {
            let id = match cache.get(&m.path) {
                Stat::Id(dev, ino) if ino == m.inode && dev_matches(&m.dev, dev) => {
                    Some((dev, ino))
                }
                _ => None,
            };
            libs.insert(Lib {
                path: m.path,
                dev: m.dev,
                inode: m.inode,
                id,
            });
        }
        bytes += libs
            .iter()
            .map(|l| l.path.len() + LIB_OVERHEAD)
            .sum::<usize>();
        if bytes > max_bytes {
            incomplete = true;
            break;
        }
        if !libs.is_empty() {
            procs.insert(
                pid,
                ProcSnapshot {
                    start: stat.start,
                    libs,
                },
            );
        }
    }
    Snapshot {
        procs,
        kernel_modules_present: env.kernel_modules() == Modules::Present,
        incomplete,
    }
}

/// Whether a recorded library was replaced under a process that still has the
/// old one mapped. The process's current mappings are indexed by (dev, inode)
/// whatever their path, so a hook that renamed `libx.so` to `libx.old` and
/// installed a replacement is still seen. A library no longer mapped (re-exec,
/// `dlclose`) is fine whatever happened to the file. Otherwise it is stale if
/// the kernel marks the mapping deleted, or the ORIGINAL path's file identity
/// now differs from the one recorded (stat against stat).
fn replaced_library(
    libs: &BTreeSet<Lib>,
    after: &[Mapping],
    mut lookup: impl FnMut(&str) -> Stat,
) -> bool {
    let mut mapped: HashMap<(&str, u64), bool> = HashMap::new();
    for m in after {
        *mapped.entry((m.dev.as_str(), m.inode)).or_default() |= m.deleted;
    }
    libs.iter().any(|lib| {
        let Some(&deleted) = mapped.get(&(lib.dev.as_str(), lib.inode)) else {
            return false;
        };
        deleted
            || lib.id.is_some_and(|(dev, ino)| match lookup(&lib.path) {
                Stat::Missing => true,
                Stat::Id(d, i) => (d, i) != (dev, ino),
                Stat::Unknown => false,
            })
    })
}

/// A supervised service found in a runit service directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    /// It comes from the directory runsvdir supervises, so `sv restart` works.
    pub active: bool,
    /// The configured service directory that supplied it (absolute, UTF-8).
    pub dir: String,
}

/// pid -> service for every supervised service directory, in priority order.
/// Directories that resolve to the same place are read once; the first
/// existing one is the active one.
pub fn service_pids(service_dirs: &[PathBuf]) -> BTreeMap<u32, Service> {
    let mut seen = BTreeSet::new();
    let mut map = BTreeMap::new();
    let mut active_dir = None;
    for dir in service_dirs {
        let Ok(real) = std::fs::canonicalize(dir) else {
            continue;
        };
        if !seen.insert(real.clone()) {
            continue;
        }
        let active = *active_dir.get_or_insert_with(|| real.clone()) == real;
        let Ok(entries) = std::fs::read_dir(&real) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !valid_service_name(&name) {
                continue;
            }
            let Some(dir_str) = dir.to_str().filter(|d| valid_service_dir(d)) else {
                continue;
            };
            let pid = std::fs::read_to_string(entry.path().join("supervise/pid"))
                .ok()
                .and_then(|p| p.trim().parse::<u32>().ok())
                .filter(|p| *p > 1);
            if let Some(pid) = pid {
                map.entry(pid).or_insert(Service {
                    name,
                    active,
                    dir: dir_str.to_owned(),
                });
            }
        }
    }
    map
}

/// The service owning `pid`: the process itself, or an ancestor within the
/// same login boundary. Attribution never crosses a session leader, a change
/// of session id or a change of uid: a desktop session descended from a
/// supervised display manager is not the display manager's own stale library.
fn service_of(
    pid: u32,
    services: &BTreeMap<u32, Service>,
    meta: impl Fn(u32) -> Option<Meta>,
) -> Option<&Service> {
    if let Some(service) = services.get(&pid) {
        return Some(service);
    }
    let mut current = pid;
    let mut child = meta(pid)?;
    for _ in 0..MAX_ANCESTORS {
        if child.stat.sid == current {
            return None;
        }
        let parent_pid = child.stat.ppid;
        if parent_pid <= 1 {
            return None;
        }
        let parent = meta(parent_pid)?;
        if parent.uid != child.uid || parent.stat.sid != child.stat.sid {
            return None;
        }
        if let Some(service) = services.get(&parent_pid) {
            return Some(service);
        }
        current = parent_pid;
        child = parent;
    }
    None
}

/// What needs a restart.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `(directory, name)` -> whether `sv restart` applies (active runit
    /// directory). Two directories may hold the same name.
    pub services: BTreeMap<(String, String), bool>,
    pub programs: Vec<(String, u32)>,
    /// The viewer's own processes (uid >= 1000) outside any service.
    pub session: u32,
    pub reboot: bool,
    /// Some processes could not be examined within the budget.
    pub incomplete: bool,
}

impl Report {
    pub fn events(&self) -> Vec<Restart> {
        let mut events: Vec<Restart> = self
            .services
            .iter()
            .map(|((dir, name), active)| Restart::Service {
                manager: if *active {
                    MANAGER_RUNIT
                } else {
                    MANAGER_RUNIT_INACTIVE
                }
                .into(),
                name: name.clone(),
                dir: dir.clone(),
            })
            .collect();
        events.extend(self.programs.iter().map(|(name, pid)| Restart::Program {
            name: name.clone(),
            pid: *pid,
        }));
        if self.session > 0 {
            events.push(Restart::Session(self.session));
        }
        if self.reboot {
            events.push(Restart::Reboot);
        }
        if self.incomplete {
            events.push(Restart::Incomplete);
        }
        events
    }
}

/// Compares the live system with `before`. Never fails: a process that
/// disappeared mid-scan is left out, and an exhausted budget only marks the
/// report incomplete.
pub fn compare(env: &Environment, before: Snapshot, limits: Limits) -> Report {
    let worker_env = env.clone();
    bounded(limits, move |deadline| {
        compare_until(&worker_env, &before, deadline)
    })
    .unwrap_or_else(|| Report {
        incomplete: true,
        ..Report::default()
    })
}

fn compare_until(env: &Environment, before: &Snapshot, deadline: Instant) -> Report {
    let mut report = Report {
        incomplete: before.incomplete,
        ..Report::default()
    };
    match env.kernel_modules() {
        Modules::Absent => report.reboot = before.kernel_modules_present,
        Modules::Unknown => report.incomplete = true,
        Modules::Present => {}
    }
    let services = service_pids(&env.service_dirs);
    let mut cache = LookupCache::new(env);
    for (&pid, snap) in &before.procs {
        if Instant::now() >= deadline {
            report.incomplete = true;
            break;
        }
        let Some(stat) = env.stat(pid) else { continue };
        if stat.start != snap.start {
            continue;
        }
        let Some((after, truncated)) = env.maps(pid, false) else {
            continue;
        };
        report.incomplete |= truncated;
        if !replaced_library(&snap.libs, &after, |p| cache.get(p)) {
            continue;
        }
        if let Some(service) = service_of(pid, &services, |p| env.meta(p)) {
            report
                .services
                .insert((service.dir.clone(), service.name.clone()), service.active);
        } else if env
            .uid(pid)
            .is_some_and(|uid| uid >= FIRST_USER_UID && Some(uid) == env.viewer_uid)
        {
            report.session += 1;
        } else if report.programs.len() < MAX_PROGRAMS {
            report.programs.push((sanitize_comm(&stat.comm), pid));
        } else {
            // Over the cap: say so rather than listing fewer than exist.
            report.incomplete = true;
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Fresh limits with their own scan gate, so a deliberately hung scan in
    /// one test cannot make another test's scan look "busy".
    fn limits() -> Limits {
        Limits {
            time: Duration::from_secs(10),
            bytes: 1 << 24,
            gate: Box::leak(Box::new(AtomicUsize::new(0))),
        }
    }

    struct Tmp(PathBuf);
    impl Tmp {
        fn new() -> Self {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "caerus-restarts-{}-{}",
                std::process::id(),
                N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("proc")).unwrap();
            Self(path)
        }
        fn write(&self, rel: &str, contents: &str) {
            let path = self.0.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        fn env(&self) -> Environment {
            Environment {
                proc_root: self.0.join("proc"),
                fs_root: self.0.join("root"),
                service_dirs: vec![self.0.join("var/service")],
                modules_dirs: vec![
                    self.0.join("root/usr/lib/modules"),
                    self.0.join("root/lib/modules"),
                ],
                release: Some("6.1.0_1".into()),
                self_pid: 1,
                max_maps_bytes: MAX_MAPS_BYTES,
                kernel_probe: None,
                viewer_uid: Some(1000),
            }
        }
        fn process(&self, pid: u32, comm: &str, ppid: u32, uid: u32, libs: &[(&str, u64, bool)]) {
            self.process_in(pid, comm, ppid, 1, uid, libs);
        }
        /// A process in session `sid` with the given libraries `(path, inode, deleted)`.
        fn process_in(
            &self,
            pid: u32,
            comm: &str,
            ppid: u32,
            sid: u32,
            uid: u32,
            libs: &[(&str, u64, bool)],
        ) {
            let dir = format!("proc/{pid}");
            self.write(
                &format!("{dir}/stat"),
                &format!("{pid} ({comm}) S {ppid} 1 {sid} 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 555 0 0\n"),
            );
            self.write(
                &format!("{dir}/status"),
                &format!("Name:\t{comm}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
            );
            self.write_maps(pid, libs);
        }
        /// The `major:minor` maps would show for files in this fixture.
        fn dev(&self) -> String {
            let d = fs::metadata(&self.0).unwrap().dev();
            format!(
                "{:x}:{:x}",
                ((d >> 8) & 0xfff) | ((d >> 32) & !0xfff),
                (d & 0xff) | ((d >> 12) & !0xff)
            )
        }
        fn write_maps(&self, pid: u32, libs: &[(&str, u64, bool)]) {
            self.write_maps_dev(pid, &self.dev(), libs);
        }
        fn write_maps_dev(&self, pid: u32, dev: &str, libs: &[(&str, u64, bool)]) {
            let maps: String = libs
                .iter()
                .map(|(p, i, d)| {
                    format!(
                        "7f00-7f01 r-xp 00000000 {dev} {i} {p}{}\n",
                        if *d { " (deleted)" } else { "" }
                    )
                })
                .collect();
            self.write(&format!("proc/{pid}/maps"), &maps);
        }
        fn disk(&self, path: &str) -> PathBuf {
            self.0.join("root").join(path.trim_start_matches('/'))
        }
        /// Creates the library file and returns its inode.
        fn lib_on_disk(&self, path: &str) -> u64 {
            self.write(&format!("root/{}", path.trim_start_matches('/')), "elf");
            fs::metadata(self.disk(path)).unwrap().ino()
        }
        /// Replaces the file the way a package manager does; returns the new inode.
        fn replace_on_disk(&self, path: &str) -> u64 {
            let full = self.disk(path);
            let tmp = full.with_extension("new");
            // Keep the old inode alive so the new file cannot reuse it.
            fs::hard_link(&full, full.with_extension("old")).unwrap();
            fs::write(&tmp, "new").unwrap();
            fs::rename(&tmp, &full).unwrap();
            fs::metadata(full).unwrap().ino()
        }
        fn run(&self, env: &Environment, before: &Snapshot) -> Report {
            compare(env, before.clone(), limits())
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn maps_lines_are_parsed_and_non_libraries_ignored() {
        let m = parse_maps_line(
            "7f1c2a000000-7f1c2a1b0000 r-xp 00028000 fd:01 1052937   /usr/lib/libc.so.6",
        )
        .unwrap();
        assert_eq!(
            (m.path.as_str(), m.dev.as_str(), m.inode, m.deleted),
            ("/usr/lib/libc.so.6", "fd:01", 1_052_937, false)
        );
        let m = parse_maps_line("1-2 r--p 0 08:02 77 /opt/my dir/libx.so (deleted)").unwrap();
        assert_eq!((m.path.as_str(), m.deleted), ("/opt/my dir/libx.so", true));
        for line in [
            "1-2 rw-p 0 00:00 0 ",
            "1-2 rw-p 0 00:00 0 [heap]",
            "1-2 r-xp 0 fd:01 5 /usr/bin/bash",
            "1-2 r-xp 0 fd:01 5 /usr/lib/libsomething.soy",
            "1-2 r-xp 0 00:01 5 /memfd:x.so (deleted)",
            "1-2 r-xp 0 00:00 0 /usr/lib/libz.so.1",
            "garbage",
            "",
        ] {
            assert_eq!(parse_maps_line(line), None, "{line:?}");
        }
    }

    #[test]
    fn stat_and_status_parsing_survives_odd_names() {
        let s =
            parse_stat("42 (a) b)) S 7 1 5 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 999 0 0").unwrap();
        assert_eq!(
            (s.comm.as_str(), s.ppid, s.sid, s.flags, s.start),
            ("a) b)", 7, 5, 4_194_304, 999)
        );
        assert_eq!(parse_stat("42 (x) S 7"), None);
        assert_eq!(parse_uid("Name:\tx\nUid:\t1000\t0\t0\t0\n"), Some(1000));
        assert_eq!(parse_uid("Name:\tx\n"), None);
        assert_eq!(sanitize_comm("a\tb\nc"), "a?b?c");
        assert_eq!(sanitize_comm("\n"), "?");
        assert_eq!(sanitize_comm(&"x".repeat(100)).len(), 32);
    }

    #[test]
    fn only_install_and_remove_verbs_are_tracked() {
        for v in [
            "INSTALL",
            "UPGRADE",
            "REINSTALL",
            "REMOVE",
            "PURGE",
            "INSTALL_FORCE",
            "REMOVE_FORCE",
            "PURGE_FORCE",
        ] {
            assert!(is_tracked_verb(v), "{v}");
        }
        for v in [
            "SYNC",
            "CLEANCACHE",
            "ADDREPO",
            "FLATPAK_INSTALL",
            "HOLD",
            "DOWNLOAD",
            "RECONFIGURE",
        ] {
            assert!(!is_tracked_verb(v), "{v}");
        }
    }

    #[test]
    fn replaced_library_is_reported_and_untouched_ones_are_not() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so.1");
        let b = t.lib_on_disk("/usr/lib/libb.so.2");
        t.process(
            10,
            "daemon",
            1,
            0,
            &[
                ("/usr/lib/liba.so.1", a, false),
                ("/usr/lib/libb.so.2", b, false),
            ],
        );
        let before = take_snapshot(&env, limits());
        assert_eq!(t.run(&env, &before), Report::default());
        t.replace_on_disk("/usr/lib/libb.so.2");
        let report = t.run(&env, &before);
        assert_eq!(report.programs, vec![("daemon".to_owned(), 10)]);
        assert!(!report.reboot && !report.incomplete);
    }

    #[test]
    fn removed_library_and_newly_deleted_mapping_are_reported() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "gone", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        fs::remove_file(t.disk("/usr/lib/liba.so")).unwrap();
        assert_eq!(t.run(&env, &before).programs.len(), 1);

        // File still present (stat equal) but the kernel flags the mapping.
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "flagged", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        t.write_maps(10, &[("/usr/lib/liba.so", a, true)]);
        assert_eq!(t.run(&env, &before).programs.len(), 1);
    }

    #[test]
    fn mappings_that_were_already_deleted_do_not_trigger() {
        let t = Tmp::new();
        let env = t.env();
        // Deleted before the transaction and absent on disk.
        t.process(10, "old", 1, 0, &[("/usr/lib/libold.so.1", 5, true)]);
        let before = take_snapshot(&env, limits());
        assert!(before.procs.is_empty());
        assert_eq!(t.run(&env, &before), Report::default());
    }

    #[test]
    fn a_process_that_reexecuted_with_the_new_library_is_not_reported() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "daemon", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        let new = t.replace_on_disk("/usr/lib/liba.so");
        // Same pid and start time, but it now maps the new inode only.
        t.write_maps(10, &[("/usr/lib/liba.so", new, false)]);
        assert_eq!(t.run(&env, &before), Report::default());
        // Still mapping the old inode (now deleted) is the stale case.
        t.write_maps(10, &[("/usr/lib/liba.so", a, true)]);
        assert_eq!(t.run(&env, &before).programs.len(), 1);
    }

    #[test]
    fn chrooted_paths_are_looked_up_as_maps_shows_them() {
        let t = Tmp::new();
        let env = t.env();
        let path = "/srv/jail/usr/lib/libx.so.1";
        let ino = t.lib_on_disk(path);
        t.process(10, "jailed", 1, 0, &[(path, ino, false)]);
        let before = take_snapshot(&env, limits());
        assert!(before.procs[&10].libs.iter().all(|l| l.id.is_some()));
        // Untouched: no false removal from a doubled prefix.
        assert_eq!(t.run(&env, &before), Report::default());
        t.replace_on_disk(path);
        assert_eq!(t.run(&env, &before).programs.len(), 1);
    }

    #[test]
    fn paths_that_did_not_resolve_at_snapshot_time_are_not_removals() {
        let t = Tmp::new();
        let env = t.env();
        // Mapped, but the helper cannot find the file (other namespace) ...
        t.process(10, "ns", 1, 0, &[("/usr/lib/libhidden.so", 77, false)]);
        // ... or finds a different file under that name.
        let other = t.lib_on_disk("/usr/lib/libother.so");
        t.process(
            11,
            "odd",
            1,
            0,
            &[("/usr/lib/libother.so", other + 1000, false)],
        );
        let before = take_snapshot(&env, limits());
        assert!(before
            .procs
            .values()
            .all(|p| p.libs.iter().all(|l| l.id.is_none())));
        assert_eq!(t.run(&env, &before), Report::default());
        t.replace_on_disk("/usr/lib/libother.so");
        assert_eq!(t.run(&env, &before), Report::default());
        // The kernel's own deleted mark still counts.
        t.write_maps(10, &[("/usr/lib/libhidden.so", 77, true)]);
        assert_eq!(t.run(&env, &before).programs, vec![("ns".to_owned(), 10)]);
    }

    #[test]
    fn moving_a_path_to_another_filesystem_with_the_same_inode_is_a_change() {
        let lib = Lib {
            path: "/usr/lib/liba.so".into(),
            dev: "fd:01".into(),
            inode: 5,
            id: Some((100, 5)),
        };
        let libs = BTreeSet::from([lib]);
        let after = [Mapping {
            path: "/usr/lib/liba.so".into(),
            dev: "fd:01".into(),
            inode: 5,
            deleted: false,
        }];
        assert!(replaced_library(&libs, &after, |_| Stat::Id(200, 5)));
        assert!(!replaced_library(&libs, &after, |_| Stat::Id(100, 5)));
        assert!(!replaced_library(&libs, &after, |_| Stat::Unknown));
    }

    #[test]
    fn unreadable_paths_and_reused_pids_are_not_reported() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "reused", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        fs::remove_file(t.disk("/usr/lib/liba.so")).unwrap();
        // Same pid, but a different start time: a new process.
        t.write(
            "proc/10/stat",
            "10 (new) S 1 1 1 0 -1 4194304 0 0 0 0 0 0 0 0 20 0 1 0 777 0 0\n",
        );
        assert_eq!(t.run(&env, &before), Report::default());
        // A process that vanished entirely is skipped without error.
        fs::remove_dir_all(t.0.join("proc/10")).unwrap();
        assert_eq!(t.run(&env, &before), Report::default());
    }

    #[test]
    fn kernel_threads_self_and_traversal_paths_are_skipped() {
        let t = Tmp::new();
        let mut env = t.env();
        env.self_pid = 12;
        t.process(11, "kworker", 2, 0, &[("/usr/lib/liba.so", 1, false)]);
        t.write(
            "proc/11/stat",
            "11 (kworker) I 2 0 0 0 -1 69238880 0 0 0 0 0 0 0 0 20 0 1 0 5 0 0\n",
        );
        t.process(12, "helper", 1, 0, &[("/usr/lib/liba.so", 1, false)]);
        assert!(take_snapshot(&env, limits()).procs.is_empty());
        assert_eq!(env.lookup("/usr/../etc/passwd"), Stat::Unknown);
    }

    #[test]
    fn services_are_mapped_from_supervise_pid_including_through_children() {
        let t = Tmp::new();
        let mut env = t.env();
        t.write("etc/runit/runsvdir/current/sshd/supervise/pid", "20\n");
        t.write("etc/runit/runsvdir/current/down/supervise/pid", "0\n");
        t.write("etc/runit/runsvdir/current/bad name/supervise/pid", "21\n");
        fs::create_dir_all(t.0.join("var")).unwrap();
        std::os::unix::fs::symlink(
            t.0.join("etc/runit/runsvdir/current"),
            t.0.join("var/service"),
        )
        .unwrap();
        env.service_dirs
            .push(t.0.join("etc/runit/runsvdir/current"));
        let map = service_pids(&env.service_dirs);
        assert_eq!(
            map.into_iter().collect::<Vec<_>>(),
            vec![(
                20,
                Service {
                    name: "sshd".into(),
                    active: true,
                    dir: t.0.join("var/service").to_str().unwrap().to_owned(),
                }
            )]
        );

        let a = t.lib_on_disk("/usr/lib/liba.so");
        let procs = [(20, 0, 20), (21, 0, 20), (22, 0, 20), (30, 1000, 30)];
        t.process_in(20, "sshd", 1, 20, 0, &[("/usr/lib/liba.so", a, false)]);
        // A root worker of the same session: same service.
        t.process_in(
            21,
            "sshd-worker",
            20,
            20,
            0,
            &[("/usr/lib/liba.so", a, false)],
        );
        // A user session forked by the daemon: login boundary, not the service.
        t.process_in(
            22,
            "sshd-user",
            20,
            22,
            1000,
            &[("/usr/lib/liba.so", a, false)],
        );
        t.process_in(30, "Xorg", 1, 30, 1000, &[("/usr/lib/liba.so", a, false)]);
        assert_eq!(procs.len(), 4);
        let before = take_snapshot(&env, limits());
        t.replace_on_disk("/usr/lib/liba.so");
        let report = t.run(&env, &before);
        let dir = t.0.join("var/service").to_str().unwrap().to_owned();
        assert_eq!(
            report.services,
            BTreeMap::from([((dir.clone(), "sshd".to_owned()), true)])
        );
        assert_eq!(report.session, 2);
        assert!(report.programs.is_empty());
        assert_eq!(
            report.events(),
            vec![
                Restart::Service {
                    manager: "runit".into(),
                    name: "sshd".into(),
                    dir,
                },
                Restart::Session(2),
            ]
        );
    }

    #[test]
    fn a_session_below_a_display_manager_does_not_blame_the_display_manager() {
        let t = Tmp::new();
        let mut env = t.env();
        t.write("var/service/lightdm/supervise/pid", "20\n");
        env.service_dirs = vec![t.0.join("var/service")];
        let a = t.lib_on_disk("/usr/lib/liba.so");
        let fresh = t.lib_on_disk("/usr/lib/libfresh.so");
        // lightdm itself has no stale mapping; its greeter (root, same
        // session) and the user's desktop (another uid and session) do.
        t.process_in(
            20,
            "lightdm",
            1,
            20,
            0,
            &[("/usr/lib/libfresh.so", fresh, false)],
        );
        t.process_in(
            25,
            "session-leader",
            20,
            25,
            1000,
            &[("/usr/lib/liba.so", a, false)],
        );
        t.process_in(
            26,
            "desktop",
            25,
            25,
            1000,
            &[("/usr/lib/liba.so", a, false)],
        );
        t.process_in(
            27,
            "same-uid-new-session",
            20,
            27,
            0,
            &[("/usr/lib/liba.so", a, false)],
        );
        let before = take_snapshot(&env, limits());
        t.replace_on_disk("/usr/lib/liba.so");
        let report = t.run(&env, &before);
        assert!(report.services.is_empty(), "{report:?}");
        assert_eq!(report.session, 2);
        assert_eq!(
            report.programs,
            vec![("same-uid-new-session".to_owned(), 27)]
        );
    }

    #[test]
    fn only_the_active_runit_directory_offers_a_restart_command() {
        let t = Tmp::new();
        let mut env = t.env();
        t.write("run/runit/runsvdir/other/live/supervise/pid", "20\n");
        t.write("etc/runit/runsvdir/current/stale/supervise/pid", "21\n");
        t.write("var/service/stale2/supervise/pid", "22\n");
        let run_current = t.0.join("run/runit/runsvdir/current");
        std::os::unix::fs::symlink(t.0.join("run/runit/runsvdir/other"), &run_current).unwrap();
        env.service_dirs = vec![
            run_current,
            t.0.join("var/service"),
            t.0.join("etc/runit/runsvdir/current"),
        ];
        let map = service_pids(&env.service_dirs);
        assert!(map[&20].active);
        assert!(!map[&21].active && !map[&22].active);
        let report = Report {
            services: BTreeMap::from([
                (("/run/x".into(), "live".into()), true),
                (("/var/service".into(), "stale".into()), false),
            ]),
            ..Report::default()
        };
        assert_eq!(
            report.events(),
            vec![
                Restart::Service {
                    manager: "runit".into(),
                    name: "live".into(),
                    dir: "/run/x".into(),
                },
                Restart::Service {
                    manager: "runit-inactive".into(),
                    name: "stale".into(),
                    dir: "/var/service".into(),
                },
            ]
        );
    }

    #[test]
    fn divergent_service_roots_sharing_a_name_keep_their_own_directory() {
        let t = Tmp::new();
        let mut env = t.env();
        t.write("run/runit/runsvdir/real/sshd/supervise/pid", "20\n");
        t.write("var/service/sshd/supervise/pid", "21\n");
        let run_current = t.0.join("run/runit/runsvdir/current");
        std::os::unix::fs::symlink(t.0.join("run/runit/runsvdir/real"), &run_current).unwrap();
        env.service_dirs = vec![run_current.clone(), t.0.join("var/service")];
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process_in(20, "runsvd", 1, 20, 0, &[("/usr/lib/liba.so", a, false)]);
        t.process_in(21, "other", 1, 21, 0, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        t.replace_on_disk("/usr/lib/liba.so");
        let report = t.run(&env, &before);
        assert_eq!(
            report.events(),
            vec![
                Restart::Service {
                    manager: "runit".into(),
                    name: "sshd".into(),
                    dir: run_current.to_str().unwrap().into(),
                },
                Restart::Service {
                    manager: "runit-inactive".into(),
                    name: "sshd".into(),
                    dir: t.0.join("var/service").to_str().unwrap().into(),
                },
            ]
        );
    }

    #[test]
    fn a_hook_that_renames_the_library_and_installs_a_replacement_is_seen() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/libx.so.1");
        t.process(10, "daemon", 1, 0, &[("/usr/lib/libx.so.1", a, false)]);
        let before = take_snapshot(&env, limits());
        let full = t.disk("/usr/lib/libx.so.1");
        fs::rename(&full, t.disk("/usr/lib/libx.old")).unwrap();
        fs::write(&full, "new").unwrap();
        // The process still maps the old inode, now under the renamed path
        // (which does not look like a shared object any more).
        t.write_maps(10, &[("/usr/lib/libx.old", a, false)]);
        assert_eq!(t.run(&env, &before).programs.len(), 1);
    }

    #[test]
    fn a_different_device_with_the_same_inode_is_not_our_file() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        // A private mount namespace maps another file with the same path and
        // inode number on a different device.
        t.process(10, "ns", 1, 0, &[]);
        t.write_maps_dev(10, "ff:07", &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        assert!(before.procs[&10].libs.iter().all(|l| l.id.is_none()));
        t.replace_on_disk("/usr/lib/liba.so");
        assert_eq!(t.run(&env, &before), Report::default());
        // An anonymous device (major 0, btrfs) is accepted on the inode alone.
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "btrfs", 1, 0, &[]);
        t.write_maps_dev(10, "0:2a", &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        assert!(before.procs[&10].libs.iter().all(|l| l.id.is_some()));
        t.replace_on_disk("/usr/lib/liba.so");
        assert_eq!(t.run(&env, &before).programs.len(), 1);
    }

    #[test]
    fn device_numbers_are_compared_like_glibc_decodes_them() {
        // makedev(0xfd, 0x01) on Linux.
        let dev = (0xfd << 8) | 0x01;
        assert!(dev_matches("fd:01", dev));
        assert!(!dev_matches("fd:02", dev));
        assert!(dev_matches("0:3f", dev));
        assert!(!dev_matches("zz", dev) && !dev_matches("fd:zz", dev));
    }

    #[test]
    fn an_oversized_maps_file_is_cut_at_a_whole_line_and_reported_incomplete() {
        let t = Tmp::new();
        let mut env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "big", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let line = format!("7f00-7f01 r-xp 0 {} {a} /usr/lib/liba.so\n", t.dev());
        let mut maps = line.repeat(3);
        maps.push_str(&line[..line.len() - 12]); // a partial final record
        t.write("proc/10/maps", &maps);
        env.max_maps_bytes = (line.len() * 3 + 10) as u64;
        let (mappings, truncated) = env.maps(10, true).unwrap();
        assert!(truncated);
        assert_eq!(mappings.len(), 3);
        let before = take_snapshot(&env, limits());
        assert!(before.incomplete);
        assert!(t.run(&env, &before).incomplete);
        // Exactly at the cap is not truncated.
        env.max_maps_bytes = (line.len() * 3 + 10_000) as u64;
        assert!(!env.maps(10, true).unwrap().1);
    }

    #[test]
    fn a_blocking_kernel_lookup_never_blocks_the_answer_or_runs_on_fallback() {
        let t = Tmp::new();
        let mut healthy = t.env();
        healthy.kernel_probe = Some(Arc::new(|| true));
        let mut env = t.env();
        let (hold, blocked) = mpsc::channel::<()>();
        let blocked = std::sync::Mutex::new(blocked);
        env.kernel_probe = Some(Arc::new(move || {
            // Blocks until `hold` is dropped, like a dead network mount.
            let _ = blocked.lock().map(|r| r.recv());
            false
        }));
        let quick = |()| Limits {
            time: Duration::from_millis(200),
            ..limits()
        };
        // If a fallback repeated the lookup on this thread, these would hang.
        let started = Instant::now();
        let stuck = quick(());
        let before = take_snapshot(&env, stuck);
        assert!(before.incomplete && before.procs.is_empty());
        let snapshot = take_snapshot(&healthy, limits());
        let report = compare(&env, snapshot, quick(()));
        assert!(report.incomplete && !report.reboot);
        // The first scan is still stuck: no second one piles up behind it.
        let again = Instant::now();
        assert!(take_snapshot(&env, stuck).incomplete);
        assert!(again.elapsed() < Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(10));
        drop(hold);
    }

    #[test]
    fn a_scan_that_cannot_start_or_panics_reports_incomplete_and_frees_the_gate() {
        let t = Tmp::new();
        let mut env = t.env();
        env.kernel_probe = Some(Arc::new(|| panic!("probe failure")));
        let lim = limits();
        assert!(take_snapshot(&env, lim).incomplete);
        // The panicked worker released the gate, so a healthy scan works.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!take_snapshot(&t.env(), lim).incomplete);
    }

    #[test]
    fn reported_programs_are_capped() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        for pid in 100..100 + u32::try_from(MAX_PROGRAMS).unwrap() + 20 {
            t.process(pid, "p", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        }
        let before = take_snapshot(&env, limits());
        fs::remove_file(t.disk("/usr/lib/liba.so")).unwrap();
        let report = t.run(&env, &before);
        assert_eq!(report.programs.len(), MAX_PROGRAMS);
        assert!(report.incomplete, "omitted programs must be disclosed");
    }

    #[test]
    fn exactly_the_cap_of_programs_is_not_incomplete() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        for pid in 100..100 + u32::try_from(MAX_PROGRAMS).unwrap() {
            t.process(pid, "p", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        }
        let before = take_snapshot(&env, limits());
        fs::remove_file(t.disk("/usr/lib/liba.so")).unwrap();
        let report = t.run(&env, &before);
        assert_eq!(report.programs.len(), MAX_PROGRAMS);
        assert!(!report.incomplete);
    }

    #[test]
    fn another_users_processes_are_programs_not_your_session() {
        let t = Tmp::new();
        let env = t.env(); // the viewer is uid 1000
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(40, "mine", 1, 1000, &[("/usr/lib/liba.so", a, false)]);
        t.process(41, "theirs", 1, 1001, &[("/usr/lib/liba.so", a, false)]);
        let before = take_snapshot(&env, limits());
        fs::remove_file(t.disk("/usr/lib/liba.so")).unwrap();
        let report = t.run(&env, &before);
        assert_eq!(report.session, 1);
        assert_eq!(report.programs, vec![("theirs".to_owned(), 41)]);
        let mut unknown = t.env();
        unknown.viewer_uid = None;
        let report = t.run(&unknown, &before);
        assert_eq!(report.session, 0);
        assert_eq!(report.programs.len(), 2);
    }

    #[test]
    fn an_unreadable_proc_listing_marks_the_snapshot_incomplete() {
        let t = Tmp::new();
        fs::remove_dir(t.0.join("proc")).unwrap();
        let snap = take_snapshot(&t.env(), limits());
        assert!(snap.incomplete);
    }

    #[test]
    fn a_failed_modules_lookup_is_unknown_not_removed() {
        let t = Tmp::new();
        let mut env = t.env();
        fs::create_dir_all(t.0.join("root/usr/lib/modules/6.1.0_1")).unwrap();
        let before = take_snapshot(&env, limits());
        assert!(before.kernel_modules_present);
        // A file in place of the modules directory is simply "not there".
        fs::remove_dir_all(t.0.join("root/usr/lib/modules")).unwrap();
        fs::write(t.0.join("root/usr/lib/modules"), "").unwrap();
        assert_eq!(env.kernel_modules(), Modules::Absent);
        fs::remove_file(t.0.join("root/usr/lib/modules")).unwrap();
        fs::create_dir_all(t.0.join("root/usr/lib/modules")).unwrap();
        // An overlong name fails with something other than "not found".
        env.release = Some("x".repeat(300));
        assert_eq!(env.kernel_modules(), Modules::Unknown);
        let report = t.run(&env, &before);
        assert!(report.incomplete);
        assert!(!report.reboot);
    }

    #[test]
    fn a_vanished_kernel_modules_directory_means_reboot() {
        let t = Tmp::new();
        let env = t.env();
        fs::create_dir_all(t.0.join("root/usr/lib/modules/6.1.0_1")).unwrap();
        let before = take_snapshot(&env, limits());
        assert!(!t.run(&env, &before).reboot);
        fs::remove_dir_all(t.0.join("root/usr/lib/modules/6.1.0_1")).unwrap();
        let report = t.run(&env, &before);
        assert!(report.reboot);
        assert_eq!(report.events(), vec![Restart::Reboot]);
        // Missing before: nothing to report even though it is missing after.
        assert!(!t.run(&env, &take_snapshot(&env, limits())).reboot);
    }

    #[test]
    fn exceeding_the_memory_or_time_budget_marks_the_result_incomplete() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        for pid in 10..20 {
            t.process(pid, "p", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        }
        let tiny = Limits {
            bytes: 150,
            ..limits()
        };
        let before = take_snapshot(&env, tiny);
        assert!(before.incomplete && before.procs.len() < 10);
        let report = t.run(&env, &before);
        assert!(report.incomplete);
        assert_eq!(report.events(), vec![Restart::Incomplete]);

        let none = Limits {
            time: Duration::ZERO,
            ..limits()
        };
        assert!(take_snapshot(&env, none).incomplete);
        let full = take_snapshot(&env, limits());
        assert!(compare(&env, full, none).incomplete);
    }

    #[test]
    fn a_hung_read_is_abandoned_instead_of_blocking_the_answer() {
        let t = Tmp::new();
        let env = t.env();
        let a = t.lib_on_disk("/usr/lib/liba.so");
        t.process(10, "p", 1, 0, &[("/usr/lib/liba.so", a, false)]);
        let quick = Limits {
            time: Duration::from_millis(200),
            ..limits()
        };
        let healthy = take_snapshot(&env, limits());
        // A FIFO with no writer blocks open(2) like a dead network mount.
        fs::remove_file(t.0.join("proc/10/maps")).unwrap();
        let fifo = t.0.join("proc/10/maps");
        if !std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|s| s.success())
        {
            return;
        }
        let started = Instant::now();
        let report = compare(&env, healthy, quick);
        assert!(report.incomplete);
        let snapshot = take_snapshot(&env, quick);
        assert!(snapshot.incomplete);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn this_machine_can_be_scanned_without_errors() {
        let env = Environment::system();
        let before = take_snapshot(&env, limits());
        let _ = compare(&env, before, limits());
    }
}
