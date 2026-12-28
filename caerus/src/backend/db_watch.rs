// SPDX-License-Identifier: GPL-3.0-or-later
//! Notices when the installed-package database changes outside Caerus
//! (someone ran `xbps-install` / `apk add` in a terminal).
//!
//! The directory is watched, not the file: both package managers replace the
//! database by writing a temporary file and renaming it over the old one, so
//! a monitor on the file itself would be left watching the unlinked inode.
//! Events are filtered by file name; the XBPS name is matched as
//! `pkgdb-*.plist` so a libxbps format bump (`pkgdb-0.38.plist`) needs no
//! change here and no FFI call.
//!
//! The decisions (is this event worth recording, is it quiet enough to
//! reload, must it wait for a dialog, was it our own transaction) are pure
//! and live in [`ChangeTracker`]; `ui::window` only supplies the clock and
//! the busy/review state and performs the reload. Idea follows the external
//! change refresh in Shelly-ALPM (be7d3805).

use gio::prelude::*;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Quiet period after the last event before reloading. Package managers
/// rewrite the database several times during one command.
pub const QUIET_MS: u64 = 1500;
/// Events this soon after a Caerus-run transaction or reload are ignored:
/// Caerus reloads itself then, and the final rename can arrive late.
pub const GRACE_MS: u64 = 3000;

/// Reads `rootdir=` from `xbps.d`-style configuration the way libxbps merges
/// it: files from `vendor_dir` first, then `etc_dir` (a file of the same name
/// in `etc_dir` replaces the vendor one), each directory in file name order,
/// the last assignment winning. Returns the metadata directory, `var/db/xbps`
/// below `rootdir` (default `/`). xbps.d(5) has no `metadir` key: libxbps sets
/// that only through its API, which Caerus leaves at the default. A
/// one-level `include=` is followed.
pub fn xbps_db_dir(etc_dir: &Path, vendor_dir: &Path) -> PathBuf {
    let mut rootdir = None;
    let list = |dir: &Path| -> Vec<(std::ffi::OsString, PathBuf)> {
        let mut files: Vec<_> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .map(|entry| (entry.file_name(), entry.path()))
            .filter(|(name, path)| {
                path.extension().is_some_and(|e| e == "conf")
                    && !name.to_string_lossy().starts_with('.')
            })
            .collect();
        files.sort();
        files
    };
    let etc_files = list(etc_dir);
    let mut ordered: Vec<PathBuf> = list(vendor_dir)
        .into_iter()
        .filter(|(name, _)| !etc_files.iter().any(|(etc_name, _)| etc_name == name))
        .map(|(_, path)| path)
        .collect();
    ordered.extend(etc_files.into_iter().map(|(_, path)| path));
    for path in ordered {
        read_rootdir(&path, false, &mut rootdir);
    }
    PathBuf::from(rootdir.unwrap_or_else(|| "/".into())).join("var/db/xbps")
}

/// Applies the `rootdir=` assignments of one configuration file to `rootdir`.
/// `include=path` is read in place, as libxbps does, but only one level deep
/// (xbps.d(5)); a relative path is taken relative to the including file's
/// directory.
fn read_rootdir(path: &Path, nested: bool, rootdir: &mut Option<String>) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for line in text.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match key.trim() {
            "rootdir" => *rootdir = Some(value.to_owned()),
            "include" if !nested => {
                let target = path.parent().unwrap_or(Path::new("/")).join(value);
                read_rootdir(&target, true, rootdir);
            }
            _ => {}
        }
    }
}

/// Directory holding the installed-package database: `/lib/apk/db` (APK) or
/// the system's configured XBPS metadata directory.
pub fn db_dir() -> PathBuf {
    if cfg!(feature = "apk") {
        PathBuf::from("/lib/apk/db")
    } else {
        xbps_db_dir(Path::new("/etc/xbps.d"), Path::new("/usr/share/xbps.d"))
    }
}

fn is_xbps_pkgdb(name: &str) -> bool {
    name.strip_prefix("pkgdb-")
        .is_some_and(|rest| rest.ends_with(".plist") && rest.len() > ".plist".len())
}

fn is_apk_installed(name: &str) -> bool {
    name == "installed"
}

/// Whether `name` is the active backend's installed-package database file.
pub fn is_db_file_name(name: &str) -> bool {
    if cfg!(feature = "apk") {
        is_apk_installed(name)
    } else {
        is_xbps_pkgdb(name)
    }
}

fn base_name(file: Option<&Path>) -> Option<String> {
    file?.file_name()?.to_str().map(str::to_owned)
}

/// Whether a monitor event means the database file was (re)written or moved
/// into place. `other` is the rename target.
pub fn is_db_change(
    event: gio::FileMonitorEvent,
    file: Option<&Path>,
    other: Option<&Path>,
) -> bool {
    use gio::FileMonitorEvent as E;
    if !matches!(
        event,
        E::Changed | E::ChangesDoneHint | E::Created | E::MovedIn | E::Renamed
    ) {
        return false;
    }
    [file, other]
        .into_iter()
        .filter_map(base_name)
        .any(|name| is_db_file_name(&name))
}

/// What to do about a recorded external change right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Nothing recorded.
    Idle,
    /// Look again after this many milliseconds.
    Wait(u64),
    /// Reload now.
    Reload,
    /// Quiet enough, but a reload, preview or review dialog is in the way:
    /// keep the record and look again when it ends.
    Defer,
    /// A Caerus transaction covered the change: forget the record.
    Drop,
}

/// Whether an event at `now` should be recorded: not while a Caerus
/// transaction runs and not within `grace` after the last one ended.
pub fn should_record(now: u64, txn_running: bool, last_txn_end: Option<u64>, grace: u64) -> bool {
    !txn_running && last_txn_end.is_none_or(|end| now.saturating_sub(end) >= grace)
}

/// Decides the next step from the time of the last recorded event. A change
/// recorded before a Caerus transaction that has since ended (or is running)
/// is covered by that transaction's own reload and dropped.
pub fn next_step(
    now: u64,
    last_change: Option<u64>,
    txn_running: bool,
    last_txn_end: Option<u64>,
    blocked: bool,
    quiet: u64,
) -> Step {
    let Some(changed) = last_change else {
        return Step::Idle;
    };
    if txn_running || last_txn_end.is_some_and(|end| end >= changed) {
        return Step::Drop;
    }
    let elapsed = now.saturating_sub(changed);
    if elapsed < quiet {
        Step::Wait(quiet - elapsed)
    } else if blocked {
        Step::Defer
    } else {
        Step::Reload
    }
}

/// Milliseconds on the GLib monotonic clock.
pub fn now_ms() -> u64 {
    u64::try_from(glib::monotonic_time() / 1000).unwrap_or(0)
}

/// Whether a Caerus-run transaction (a batch of helper package commands) is
/// running, and when the last one ended. Reloads and previews do not count.
#[derive(Default)]
pub struct TxnActivity {
    running: Cell<u32>,
    last_end: Cell<Option<u64>>,
}

impl TxnActivity {
    pub fn begin(&self) {
        self.running.set(self.running.get() + 1);
    }

    pub fn end(&self, now: u64) {
        self.running.set(self.running.get().saturating_sub(1));
        self.last_end.set(Some(now));
    }

    pub fn running(&self) -> bool {
        self.running.get() > 0
    }

    pub fn last_end(&self) -> Option<u64> {
        self.last_end.get()
    }
}

thread_local! {
    static TXN: Rc<TxnActivity> = Rc::default();
}

/// The GUI thread's transaction tracker, fed by `Transaction::run_batch`.
pub fn txn_activity() -> Rc<TxnActivity> {
    TXN.with(Rc::clone)
}

/// Marks a transaction as running until dropped, so a batch that is
/// discarded without finishing cannot leave the watcher suppressed forever.
pub struct TxnGuard(Rc<TxnActivity>);

impl TxnGuard {
    pub fn begin() -> Self {
        let txn = txn_activity();
        txn.begin();
        Self(txn)
    }
}

impl Drop for TxnGuard {
    fn drop(&mut self) {
        self.0.end(now_ms());
    }
}

/// Debounce state for external database changes. Times are milliseconds on
/// any monotonic clock.
#[derive(Default)]
pub struct ChangeTracker {
    last_change: Cell<Option<u64>>,
    timer_armed: Cell<bool>,
    retries: Cell<u8>,
}

/// How many times a failed external-change reload is tried again.
pub const MAX_RELOAD_RETRIES: u8 = 3;

impl ChangeTracker {
    /// Records a database event; true if it was kept.
    pub fn on_event(&self, now: u64, txn: &TxnActivity) -> bool {
        let keep = should_record(now, txn.running(), txn.last_end(), GRACE_MS);
        if keep {
            self.last_change.set(Some(now));
        }
        keep
    }

    /// The step for `now`; `Reload` and `Drop` clear the record. `blocked`
    /// is a reload, sync, preview or review dialog in progress.
    pub fn step(&self, now: u64, txn: &TxnActivity, blocked: bool) -> Step {
        let step = next_step(
            now,
            self.last_change.get(),
            txn.running(),
            txn.last_end(),
            blocked,
            QUIET_MS,
        );
        if matches!(step, Step::Reload | Step::Drop) {
            self.last_change.set(None);
        }
        step
    }

    /// A reload that `step` released failed before publishing data: record
    /// the change again so it is retried, up to [`MAX_RELOAD_RETRIES`] times.
    /// A newer event received during the load is kept as it is.
    pub fn reload_failed(&self, now: u64) -> bool {
        let tries = self.retries.get();
        if tries >= MAX_RELOAD_RETRIES {
            self.retries.set(0);
            return false;
        }
        self.retries.set(tries + 1);
        if self.last_change.get().is_none() {
            self.last_change.set(Some(now));
        }
        true
    }

    /// The reload succeeded: forget earlier failures.
    pub fn reload_succeeded(&self) {
        self.retries.set(0);
    }

    /// Claims the single pending timer; false if one is already armed.
    pub fn arm_timer(&self) -> bool {
        !self.timer_armed.replace(true)
    }

    pub fn timer_fired(&self) {
        self.timer_armed.set(false);
    }
}

/// Whether the database file in `dir` was written at or after `since`.
/// Covers writes made between a package snapshot and the monitor attaching,
/// which raise no event. Blocking: call off the GTK thread.
pub fn db_modified_since(dir: &Path, since: std::time::SystemTime) -> bool {
    // File timestamps come from a coarse kernel clock that can trail
    // `SystemTime::now()` by a few milliseconds.
    let since = since - std::time::Duration::from_millis(100);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_str().is_some_and(is_db_file_name)
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= since)
    })
}

/// Keeps the directory monitor alive; dropping it stops the watch.
pub struct DbWatch {
    monitor: gio::FileMonitor,
}

impl Drop for DbWatch {
    fn drop(&mut self) {
        self.monitor.cancel();
    }
}

/// Watches the database directory `dir` and calls `on_change` (on the main
/// context) for each relevant event. `None` if it cannot be monitored.
pub fn watch(dir: &Path, on_change: impl Fn() + 'static) -> Option<DbWatch> {
    let dir = gio::File::for_path(dir);
    let monitor = dir
        .monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE)
        .ok()?;
    monitor.connect_changed(move |_, file, other, event| {
        if is_db_change(
            event,
            file.path().as_deref(),
            other.and_then(gio::prelude::FileExt::path).as_deref(),
        ) {
            on_change();
        }
    });
    Some(DbWatch { monitor })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gio::FileMonitorEvent as E;

    #[test]
    fn a_db_write_after_the_snapshot_is_detected() {
        use std::time::{Duration, SystemTime};
        let dir = std::env::temp_dir().join(format!(
            "caerus-dbstamp-{}-{}",
            std::process::id(),
            now_ms()
        ));
        std::fs::create_dir(&dir).unwrap();
        let name = if cfg!(feature = "apk") {
            "installed"
        } else {
            "pkgdb-0.38.plist"
        };
        let file = std::fs::File::create(dir.join(name)).unwrap();
        let now = SystemTime::now();
        file.set_modified(now - Duration::from_secs(60)).unwrap();
        assert!(!db_modified_since(&dir, now));
        file.set_modified(now + Duration::from_secs(1)).unwrap();
        assert!(db_modified_since(&dir, now));
        std::fs::write(dir.join("unrelated"), b"x").unwrap();
        assert!(!db_modified_since(&dir, now + Duration::from_secs(60)));
    }

    #[test]
    fn xbps_name_matching_ignores_version_and_temp_files() {
        assert!(is_xbps_pkgdb("pkgdb-0.38.plist"));
        assert!(is_xbps_pkgdb("pkgdb-0.99.plist"));
        assert!(!is_xbps_pkgdb("pkgdb-.plist"));
        assert!(!is_xbps_pkgdb("pkgdb-0.38.plist.tmp"));
        assert!(!is_xbps_pkgdb(".pkgdb-0.38.plist"));
        assert!(!is_xbps_pkgdb("lock"));
        assert!(is_apk_installed("installed"));
        assert!(!is_apk_installed("installed.new"));
    }

    #[test]
    fn events_are_filtered_by_kind_and_name() {
        let name = if cfg!(feature = "apk") {
            "installed"
        } else {
            "pkgdb-0.38.plist"
        };
        let db = Path::new("/d").join(name);
        let other = Path::new("/d/other");
        assert!(is_db_change(E::Created, Some(&db), None));
        assert!(is_db_change(E::MovedIn, Some(&db), None));
        assert!(is_db_change(E::ChangesDoneHint, Some(&db), None));
        assert!(is_db_change(E::Renamed, Some(other), Some(&db)));
        assert!(!is_db_change(E::Deleted, Some(&db), None));
        assert!(!is_db_change(E::AttributeChanged, Some(&db), None));
        assert!(!is_db_change(E::Created, Some(other), None));
        assert!(!is_db_change(E::Created, None, None));
    }

    #[test]
    fn recording_respects_running_transaction_and_grace_window() {
        assert!(should_record(10, false, None, 3000));
        assert!(!should_record(10, true, None, 3000));
        assert!(!should_record(4000, false, Some(2000), 3000));
        assert!(should_record(5000, false, Some(2000), 3000));
        assert!(!should_record(1000, false, Some(2000), 3000));
    }

    #[test]
    fn next_step_debounces_defers_and_drops() {
        let q = 1500;
        assert_eq!(next_step(0, None, false, None, false, q), Step::Idle);
        assert_eq!(
            next_step(100, Some(0), false, None, false, q),
            Step::Wait(1400)
        );
        assert_eq!(
            next_step(1500, Some(0), false, None, false, q),
            Step::Reload
        );
        assert_eq!(next_step(9000, Some(0), false, None, true, q), Step::Defer);
        assert_eq!(
            next_step(100, Some(0), false, None, true, q),
            Step::Wait(1400)
        );
        assert_eq!(next_step(9000, Some(0), true, None, false, q), Step::Drop);
        // A transaction that ended after the change covers it ...
        assert_eq!(
            next_step(9000, Some(10), false, Some(500), false, q),
            Step::Drop
        );
        // ... one that ended before it does not.
        assert_eq!(
            next_step(9000, Some(600), false, Some(500), false, q),
            Step::Reload
        );
    }

    #[test]
    fn tracker_coalesces_bursts_into_one_reload() {
        let (t, x) = (ChangeTracker::default(), TxnActivity::default());
        assert!(t.on_event(1000, &x));
        assert!(t.on_event(2000, &x));
        assert!(t.on_event(2900, &x));
        assert_eq!(t.step(3000, &x, false), Step::Wait(1400));
        assert_eq!(t.step(4400, &x, false), Step::Reload);
        assert_eq!(t.step(9000, &x, false), Step::Idle);
    }

    #[test]
    fn tracker_ignores_own_transactions() {
        let (t, x) = (ChangeTracker::default(), TxnActivity::default());
        x.begin();
        assert!(!t.on_event(100, &x));
        x.end(500);
        assert!(!t.on_event(2000, &x));
        assert_eq!(t.step(10_000, &x, false), Step::Idle);
        assert!(t.on_event(3500, &x));
    }

    #[test]
    fn tracker_drops_change_recorded_before_a_transaction() {
        let (t, x) = (ChangeTracker::default(), TxnActivity::default());
        assert!(t.on_event(0, &x));
        x.begin();
        assert_eq!(t.step(2000, &x, false), Step::Drop);
        x.end(2500);
        // Deferred change, transaction runs and ends meanwhile.
        assert!(t.on_event(10_000, &x));
        assert_eq!(t.step(12_000, &x, true), Step::Defer);
        x.begin();
        x.end(13_000);
        assert_eq!(t.step(60_000, &x, false), Step::Drop);
    }

    #[test]
    fn change_during_reload_or_preview_stays_pending() {
        // apk finishes after an in-flight load took its snapshot.
        let (t, x) = (ChangeTracker::default(), TxnActivity::default());
        assert!(t.on_event(1000, &x));
        assert_eq!(t.step(5000, &x, true), Step::Defer);
        assert_eq!(t.step(6000, &x, true), Step::Defer);
        // Load / preview finished or was cancelled: now it reloads.
        assert_eq!(t.step(7000, &x, false), Step::Reload);
    }

    #[test]
    fn change_deferred_by_review_survives_cancelled_review() {
        let (t, x) = (ChangeTracker::default(), TxnActivity::default());
        assert!(t.on_event(0, &x));
        assert_eq!(t.step(2000, &x, true), Step::Defer); // Pending Changes open
        assert_eq!(t.step(20_000, &x, true), Step::Defer); // preview, no txn run
        assert_eq!(t.step(40_000, &x, false), Step::Reload); // cancelled
        assert_eq!(t.step(40_001, &x, false), Step::Idle);
    }

    #[test]
    fn txn_guard_ends_on_drop() {
        let activity = txn_activity();
        let guard = TxnGuard::begin();
        assert!(activity.running());
        drop(guard);
        assert!(!activity.running());
        assert!(activity.last_end().is_some());
    }

    #[test]
    fn txn_activity_counts_overlapping_batches() {
        let x = TxnActivity::default();
        assert!(!x.running());
        x.begin();
        x.begin();
        x.end(5);
        assert!(x.running());
        x.end(9);
        assert!(!x.running());
        assert_eq!(x.last_end(), Some(9));
        x.end(10); // unbalanced end never underflows
        assert!(!x.running());
    }

    fn fixture(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caerus-dbwatch-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc")).unwrap();
        std::fs::create_dir_all(dir.join("vendor")).unwrap();
        dir
    }

    #[test]
    fn xbps_conf_defaults_and_overrides() {
        let d = fixture("conf");
        let (etc, vendor) = (d.join("etc"), d.join("vendor"));
        assert_eq!(xbps_db_dir(&etc, &vendor), Path::new("/var/db/xbps"));
        std::fs::write(
            vendor.join("a.conf"),
            "rootdir=/vendor
metadir=/ignored
",
        )
        .unwrap();
        assert_eq!(xbps_db_dir(&etc, &vendor), Path::new("/vendor/var/db/xbps"));
        // Same-named /etc file replaces the vendor one entirely.
        std::fs::write(
            etc.join("a.conf"),
            "# rootdir=/no
rootdir = /etc-root
",
        )
        .unwrap();
        assert_eq!(
            xbps_db_dir(&etc, &vendor),
            Path::new("/etc-root/var/db/xbps")
        );
        // Later files win; dotfiles and non-.conf files are ignored.
        std::fs::write(
            etc.join("b.conf"),
            "rootdir=/mnt/target
",
        )
        .unwrap();
        std::fs::write(
            etc.join(".c.conf"),
            "rootdir=/hidden
",
        )
        .unwrap();
        std::fs::write(
            etc.join("d.txt"),
            "rootdir=/text
",
        )
        .unwrap();
        assert_eq!(
            xbps_db_dir(&etc, &vendor),
            Path::new("/mnt/target/var/db/xbps")
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn xbps_conf_follows_one_level_of_include() {
        let d = fixture("include");
        let (etc, vendor) = (d.join("etc"), d.join("vendor"));
        let outer = d.join("outer.conf");
        let inner = d.join("inner.conf");
        std::fs::write(&inner, "rootdir=/deep\n").unwrap();
        std::fs::write(&outer, "rootdir=/mnt/target\ninclude=inner.conf\n").unwrap();
        std::fs::write(etc.join("a.conf"), format!("include={}\n", outer.display())).unwrap();
        // The include is read in place and its own include is ignored.
        assert_eq!(
            xbps_db_dir(&etc, &vendor),
            Path::new("/mnt/target/var/db/xbps")
        );
        std::fs::write(&outer, "rootdir=/mnt/target\n").unwrap();
        assert_eq!(
            xbps_db_dir(&etc, &vendor),
            Path::new("/mnt/target/var/db/xbps")
        );
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn failed_reload_is_retried_a_bounded_number_of_times() {
        let t = ChangeTracker::default();
        let txn = TxnActivity::default();
        assert!(t.on_event(0, &txn));
        assert_eq!(t.step(QUIET_MS, &txn, false), Step::Reload);
        assert_eq!(t.step(QUIET_MS, &txn, false), Step::Idle);
        for i in 0..MAX_RELOAD_RETRIES {
            assert!(t.reload_failed(10_000 * u64::from(i)));
            assert_eq!(
                t.step(10_000 * u64::from(i) + QUIET_MS, &txn, false),
                Step::Reload
            );
        }
        assert!(!t.reload_failed(99_999));
        assert_eq!(t.step(200_000, &txn, false), Step::Idle);
    }

    #[test]
    fn failed_reload_keeps_a_newer_event() {
        let t = ChangeTracker::default();
        let txn = TxnActivity::default();
        t.on_event(0, &txn);
        t.step(QUIET_MS, &txn, false);
        t.on_event(2000, &txn); // arrives during the load
        assert!(t.reload_failed(3000));
        assert_eq!(t.step(2000 + QUIET_MS, &txn, false), Step::Reload);
    }

    #[test]
    fn timer_is_claimed_once() {
        let t = ChangeTracker::default();
        assert!(t.arm_timer());
        assert!(!t.arm_timer());
        t.timer_fired();
        assert!(t.arm_timer());
    }

    #[test]
    fn monitor_reports_atomic_rename_of_database() {
        let root = fixture("monitor");
        let dir = root.join("db");
        std::fs::create_dir_all(&dir).unwrap();
        let name = if cfg!(feature = "apk") {
            "installed"
        } else {
            "pkgdb-0.38.plist"
        };
        // A private context: the shared default one also holds sources other
        // tests attach from their own threads, which this thread must not run.
        let ctx = glib::MainContext::new();
        let hits = std::rc::Rc::new(Cell::new(0u32));
        let counter = hits.clone();
        let watch = ctx
            .with_thread_default(|| {
                watch(&dir, move || counter.set(counter.get() + 1)).expect("monitor")
            })
            .unwrap();
        // Unrelated file first: must not count.
        std::fs::write(dir.join("lock"), "x").unwrap();
        let tmp = dir.join("tmp-new");
        std::fs::write(&tmp, "db").unwrap();
        std::fs::rename(&tmp, dir.join(name)).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while hits.get() == 0 && std::time::Instant::now() < deadline {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(watch);
        std::fs::remove_dir_all(&root).ok();
        assert!(hits.get() > 0, "rename into place was not reported");
    }
}
