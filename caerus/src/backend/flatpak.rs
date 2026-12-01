//! Read-only Flatpak catalogue. All CLI queries explicitly select an installation.

/// Columns: application, name, version, branch, origin, size for installed
/// apps; remote-ls omits origin and uses installed-size instead of size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlatpakApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub branch: String,
    pub remote: String,
    pub installed: bool,
    pub installed_size: u64,
}

// --columns is available in Flatpak 1.2+. Flags checked against 1.18.6.
// Assumption: non-terminal --columns output is headerless TSV. This host has
// no populated installation to verify a real row. LC_ALL=C fixes size units;
// :full prevents ellipsization. Empty version/name fields must be preserved.
pub fn parse_flatpak_list(output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, None)
}

pub fn parse_remote_ls(remote: &str, output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, Some(remote))
}

fn parse_rows(output: &str, remote: Option<&str>) -> Vec<FlatpakApp> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            let expected = if remote.is_some() { 5 } else { 6 };
            if fields.len() != expected || fields[0].is_empty() {
                return None;
            }
            Some(FlatpakApp {
                id: fields[0].into(),
                name: fields[1].into(),
                version: fields[2].into(),
                branch: fields[3].into(),
                remote: remote.unwrap_or(fields[4]).into(),
                installed: remote.is_none(),
                installed_size: parse_size(fields[expected - 1]),
            })
        })
        .collect()
}

fn parse_size(value: &str) -> u64 {
    if let Ok(bytes) = value.trim().parse() {
        return bytes;
    }
    let mut fields = value.split_whitespace();
    let Some(number) = fields.next().and_then(|s| s.parse::<f64>().ok()) else {
        return 0;
    };
    let multiplier = match fields.next() {
        Some("B" | "bytes") => 1.0,
        Some("kB" | "KB") => 1e3,
        Some("MB") => 1e6,
        Some("GB") => 1e9,
        Some("TB") => 1e12,
        Some("KiB") => 1024.0,
        Some("MiB") => 1_048_576.0,
        Some("GiB") => 1_073_741_824.0,
        _ => return 0,
    };
    if number.is_finite() && number >= 0.0 {
        (number * multiplier) as u64
    } else {
        0
    }
}

use crate::backend::flatpak_session::{FlatpakScope, FlatpakScopeExt};
use gio::prelude::*;
use glib::subclass::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct FlatpakAppObject {
        pub app: RefCell<FlatpakApp>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FlatpakAppObject {
        const NAME: &'static str = "CaerusFlatpakAppObject";
        type Type = super::FlatpakAppObject;
    }
    impl ObjectImpl for FlatpakAppObject {}
}

glib::wrapper! {
    pub struct FlatpakAppObject(ObjectSubclass<imp::FlatpakAppObject>);
}

impl FlatpakAppObject {
    pub fn new(app: FlatpakApp) -> Self {
        let object: Self = glib::Object::new();
        object.imp().app.replace(app);
        object
    }

    pub fn app(&self) -> FlatpakApp {
        self.imp().app.borrow().clone()
    }
}

pub fn flatpak_available() -> bool {
    glib::find_program_in_path("flatpak").is_some()
}

fn query(args: &[&str]) -> Result<String, String> {
    let output = Command::new("flatpak")
        .args(args)
        .env("LC_ALL", "C")
        .output()
        .map_err(|error| format!("Could not run flatpak: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "flatpak {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("Invalid Flatpak output: {error}"))
}

fn merge_apps(installed: Vec<FlatpakApp>, available: Vec<FlatpakApp>) -> Vec<FlatpakApp> {
    let mut apps = BTreeMap::new();
    for app in installed.into_iter().chain(available) {
        apps.entry(app.id.clone()).or_insert(app);
    }
    apps.into_values().collect()
}

fn load_apps(scope: FlatpakScope) -> Result<Vec<FlatpakApp>, String> {
    let scope_flag = scope.flag();
    let installed = parse_flatpak_list(&query(&[
        "list",
        scope_flag,
        "--app",
        "--columns=application:full,name:full,version:full,branch:full,origin:full,size",
    ])?);
    let remotes = query(&["remotes", scope_flag, "--columns=name:full"])?;
    let mut available = Vec::new();
    for remote in remotes.lines().filter(|name| !name.is_empty()) {
        available.extend(parse_remote_ls(
            remote,
            &query(&[
                "remote-ls",
                scope_flag,
                "--app",
                "--cached",
                "--columns=application:full,name:full,version:full,branch:full,installed-size",
                "--",
                remote,
            ])?,
        ));
    }
    Ok(merge_apps(installed, available))
}

/// Tracks exactly when a load request should be sent to the worker thread,
/// so that a scope change or reload arriving while a load is already in
/// flight is remembered instead of silently dropped, and a reply is applied
/// only if it answers the scope currently selected.
///
/// Without this, `set_scope` during an in-flight load would record the new
/// scope but send no request (one was "already running"); the in-flight
/// reply — for the *old* scope — would then be spliced into the list, so
/// the UI showed the new scope selected but the old scope's apps listed,
/// and actions (install/remove) would run against the wrong installation.
#[derive(Default)]
struct LoadScheduler {
    loading: bool,
    dirty: bool,
}

impl LoadScheduler {
    /// Call when a load is wanted (initial load, scope change, or an
    /// explicit reload). Returns `true` if the caller should now send a
    /// request to the worker; `false` means a load is already in flight
    /// and this request has been remembered as `dirty` instead.
    fn request(&mut self) -> bool {
        if self.loading {
            self.dirty = true;
            false
        } else {
            self.loading = true;
            true
        }
    }

    /// Call when a reply arrives. `matches_current_scope` is whether the
    /// reply answers the scope the store is currently set to (a reply for
    /// an old, superseded scope must be discarded, not applied). Returns
    /// `true` if another request should be sent immediately for the
    /// current scope, because one was requested while this reply's load
    /// was in flight.
    fn reply(&mut self, matches_current_scope: bool) -> ReplyAction {
        self.loading = false;
        let resend = std::mem::take(&mut self.dirty) || !matches_current_scope;
        if resend {
            self.loading = true;
        }
        ReplyAction {
            apply: matches_current_scope,
            resend,
        }
    }
}

struct ReplyAction {
    /// Whether this reply's results answer the current scope and should be
    /// applied to the list/error state.
    apply: bool,
    /// Whether a new request should be sent immediately (for the current
    /// scope) because this reply is stale or another request queued up
    /// while it was in flight.
    resend: bool,
}

struct Inner {
    list: gio::ListStore,
    scheduler: RefCell<LoadScheduler>,
    error: RefCell<Option<String>>,
    scope: Cell<FlatpakScope>,
    reload: mpsc::Sender<FlatpakScope>,
    on_update: RefCell<Vec<Box<dyn Fn()>>>,
}

/// Runs every registered `connect_update` callback. Called whenever
/// `loading()`/`error()`/`list()` may have changed, so UI code doesn't have
/// to poll or rely solely on the list's own `items-changed` (which never
/// fires for a load that fails, leaving a failure indistinguishable from
/// "no apps installed" unless something else announces it).
fn notify(inner: &Rc<Inner>) {
    for callback in inner.on_update.borrow().iter() {
        callback();
    }
}

/// A single read-only worker owns CLI queries. Only the main loop updates the
/// GObject model. Dropping the last store closes the request channel and stops
/// its worker; the polling source retains only a weak reference.
#[derive(Clone)]
pub struct FlatpakStore {
    inner: Rc<Inner>,
}

impl FlatpakStore {
    /// `initial_scope` is the scope the very first load queries — callers
    /// that restore a persisted scope (window-state.conf) must pass it here
    /// rather than constructing with the default and calling `set_scope`
    /// afterward, since the first load is already sent to the worker
    /// before `new` returns.
    pub fn new(initial_scope: FlatpakScope) -> Self {
        let (reload, requests) = mpsc::channel::<FlatpakScope>();
        let (results, replies) = mpsc::channel();
        // If the OS refuses this thread, `requests` (moved into the
        // closure that never ran) drops with it, so the next
        // `reload.send()` in `send_load_request` fails immediately and
        // that already-handled path reports "Flatpak worker stopped"
        // instead of this panicking on catalogue construction.
        let _ = std::thread::Builder::new()
            .name("caerus-flatpak-worker".into())
            .spawn(move || {
                while let Ok(scope) = requests.recv() {
                    if results.send((scope, load_apps(scope))).is_err() {
                        break;
                    }
                }
            });
        let inner = Rc::new(Inner {
            list: gio::ListStore::new::<FlatpakAppObject>(),
            scheduler: RefCell::new(LoadScheduler::default()),
            error: RefCell::new(None),
            scope: Cell::new(initial_scope),
            reload,
            on_update: RefCell::new(Vec::new()),
        });
        let weak = Rc::downgrade(&inner);
        glib::source::timeout_add_local(Duration::from_millis(30), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            while let Ok((reply_scope, result)) = replies.try_recv() {
                let action = inner
                    .scheduler
                    .borrow_mut()
                    .reply(reply_scope == inner.scope.get());
                if action.apply {
                    match result {
                        Ok(apps) => {
                            inner.error.replace(None);
                            let objects: Vec<_> =
                                apps.into_iter().map(FlatpakAppObject::new).collect();
                            inner.list.splice(0, inner.list.n_items(), &objects);
                        }
                        Err(error) => {
                            eprintln!("caerus: {error}");
                            inner.error.replace(Some(error));
                        }
                    }
                }
                if action.resend {
                    send_load_request(&inner);
                }
                notify(&inner);
            }
            glib::ControlFlow::Continue
        });
        let store = Self { inner };
        store.load_async();
        store
    }

    pub fn list(&self) -> gio::ListStore {
        self.inner.list.clone()
    }

    /// Switches which installation (user vs. system) subsequent loads query,
    /// and reloads immediately against the new scope.
    pub fn set_scope(&self, scope: FlatpakScope) {
        self.inner.scope.set(scope);
        self.load_async();
    }

    pub fn load_async(&self) {
        if self.inner.scheduler.borrow_mut().request() {
            send_load_request(&self.inner);
        }
        // `request()` always leaves `loading` true (either this call just
        // started it, or it was already true and the request is queued as
        // `dirty`), so observers must be told now: otherwise a scope switch
        // or reload leaves the previous scope's list on screen, actionable,
        // until the reply for the new load arrives.
        notify(&self.inner);
    }

    /// Whether a load is currently running. The UI uses this, together with
    /// `error()`, to tell "still loading" apart from "loaded and empty" and
    /// "failed to load".
    pub fn loading(&self) -> bool {
        self.inner.scheduler.borrow().loading
    }

    /// The error from the most recently completed load for the current
    /// scope, if it failed. Cleared on the next successful load.
    pub fn error(&self) -> Option<String> {
        self.inner.error.borrow().clone()
    }

    /// Registers a callback run after every state change (`loading()`,
    /// `error()`, or the list's contents may all have just changed).
    pub fn connect_update(&self, f: impl Fn() + 'static) {
        self.inner.on_update.borrow_mut().push(Box::new(f));
    }

    /// A non-owning handle. Observers (page-level signal closures) must hold
    /// this, not a `FlatpakStore` clone: `Inner` already owns the worker
    /// channel and the polling source, and it also owns `list` and
    /// `on_update`, the very places those closures get attached to. A
    /// closure that captured a strong `FlatpakStore` there would keep
    /// `Inner` alive through itself, forming a cycle neither side can break,
    /// so the worker thread and polling source would outlive the page.
    pub fn downgrade(&self) -> WeakFlatpakStore {
        WeakFlatpakStore {
            inner: Rc::downgrade(&self.inner),
        }
    }
}

#[derive(Clone)]
pub struct WeakFlatpakStore {
    inner: std::rc::Weak<Inner>,
}

impl WeakFlatpakStore {
    pub fn upgrade(&self) -> Option<FlatpakStore> {
        self.inner.upgrade().map(|inner| FlatpakStore { inner })
    }
}

fn send_load_request(inner: &Rc<Inner>) {
    if inner.reload.send(inner.scope.get()).is_err() {
        inner.scheduler.borrow_mut().loading = false;
        inner.error.replace(Some("Flatpak worker stopped".into()));
        notify(inner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_change_during_in_flight_load_is_not_dropped() {
        // Reproduces: user toggles to System while the initial User load is
        // still running. Before the fix, `request()` saw `loading` already
        // true and returned without remembering anything, so the scope
        // change was lost: the next (and only) reply was the stale User
        // load, which got applied, and nothing was ever sent for System.
        let mut sched = LoadScheduler::default();
        assert!(sched.request(), "first request should send immediately");
        assert!(
            !sched.request(),
            "a request while loading must not send a second one"
        );

        // The in-flight reply answers the *old* scope (User), which no
        // longer matches the current scope (System) by the time it
        // arrives.
        let action = sched.reply(false);
        assert!(
            !action.apply,
            "a reply for a scope we've since moved away from must not be applied"
        );
        assert!(
            action.resend,
            "the dropped scope-change request must be resent once the in-flight reply lands"
        );
    }

    #[test]
    fn reload_requested_during_in_flight_load_is_resent_after_reply() {
        let mut sched = LoadScheduler::default();
        assert!(sched.request());
        assert!(!sched.request(), "reload while loading must be queued");

        // This reply matches the current scope (no scope change happened,
        // just a reload request arrived mid-flight), but the queued reload
        // still needs to be resent so the reload isn't silently dropped.
        let action = sched.reply(true);
        assert!(action.apply);
        assert!(action.resend);
    }

    #[test]
    fn reply_matching_current_scope_with_no_pending_request_is_applied_and_quiescent() {
        let mut sched = LoadScheduler::default();
        assert!(sched.request());
        let action = sched.reply(true);
        assert!(action.apply);
        assert!(!action.resend, "no request should be in flight anymore");
        assert!(sched.request(), "scheduler must be ready to send again");
    }

    #[test]
    fn formatted_sizes_empty_versions_and_malformed_rows() {
        let apps =
            parse_flatpak_list("org.example.App\tExample\t\tstable\tflathub\t45.0 MB\ninvalid\n");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].version, "");
        assert_eq!(apps[0].installed_size, 45_000_000);
        assert_eq!(parse_size("1.5 MiB"), 1_572_864);
        for value in ["", "unknown", "-1 MB", "NaN MB", "1 widgets"] {
            assert_eq!(parse_size(value), 0, "{value}");
        }
    }

    #[test]
    fn installed_apps_win_deduplication() {
        let installed = parse_flatpak_list("org.example.App\tInstalled\t1\tstable\tlocal\t1\n");
        let available = parse_remote_ls(
            "flathub",
            "org.example.App\tAvailable\t2\tstable\t2\norg.example.Other\tOther\t1\tstable\t3\n",
        );
        let apps = merge_apps(installed, available);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "Installed");
        assert!(apps[0].installed);
        assert!(!apps[1].installed);
        let object = FlatpakAppObject::new(apps[0].clone());
        assert_eq!(object.app(), apps[0]);
    }

    #[test]
    fn parse_flatpak_list_reads_installed_apps() {
        let apps =
            parse_flatpak_list("org.example.App\tExample App\t1.2.3\tstable\tflathub\t45000000\n");
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].id, "org.example.App");
        assert!(apps[0].installed);
        assert_eq!(apps[0].installed_size, 45000000);
    }

    #[test]
    fn empty_outputs_are_empty() {
        assert!(parse_flatpak_list("").is_empty());
        assert!(parse_remote_ls("flathub", "").is_empty());
    }

    #[test]
    fn parse_remote_ls_marks_apps_not_installed() {
        let apps = parse_remote_ls(
            "flathub",
            "org.example.Other\tOther App\t2.0\tstable\t10000000\n",
        );
        assert_eq!(apps.len(), 1);
        assert!(!apps[0].installed);
        assert_eq!(apps[0].remote, "flathub");
    }
}
