//! Read-only Flatpak catalogue. All CLI queries explicitly select an installation.

/// Columns: application, name, version, branch, origin, size for installed
/// apps; remote-ls omits origin and uses installed-size instead of size.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlatpakApp {
    pub id: String,
    pub name: String,
    pub version: String,
    pub branch: String,
    /// The ref's architecture; empty only for rows built without one.
    pub arch: String,
    pub remote: String,
    pub installed: bool,
    pub installed_size: u64,
    /// Details from the remote's AppStream data, when it has any.
    pub meta: Option<std::sync::Arc<crate::backend::flatpak_appstream::AppMeta>>,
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
            // id, name, version, branch, arch, [origin,] size
            let expected = if remote.is_some() { 6 } else { 7 };
            if fields.len() != expected || fields[0].is_empty() {
                return None;
            }
            Some(FlatpakApp {
                id: fields[0].into(),
                name: fields[1].into(),
                version: fields[2].into(),
                branch: fields[3].into(),
                arch: fields[4].into(),
                remote: remote.unwrap_or(fields[5]).into(),
                installed: remote.is_none(),
                installed_size: parse_size(fields[expected - 1]),
                meta: None,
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

use crate::backend::flatpak_session::FlatpakScope;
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

/// A `flatpak` invocation whose output Caerus can parse. Flatpak translates
/// its messages, and the parsers only know the English text, so the locale is
/// pinned. `G_MESSAGES_DEBUG` is dropped because GLib prints debug and info
/// messages to stdout, where they would be read as catalogue rows, remote
/// names or progress lines (Caerus started with `G_MESSAGES_DEBUG=all`
/// otherwise lists none of the remotes).
pub fn command() -> Command {
    let mut command = Command::new("flatpak");
    command.env("LC_ALL", "C").env_remove("G_MESSAGES_DEBUG");
    command
}

fn query(args: &[&str]) -> Result<String, String> {
    let output = command()
        .args(args)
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

/// An installed app hides every remote's offer of the same (id, branch):
/// Flatpak can't install a ref twice in one installation. Offers of an app
/// that isn't installed are deduplicated by (id, branch, remote) instead,
/// so the same ID on two remotes (flathub and flathub-beta) or two
/// branches stays two rows, and every action can name exactly which one it
/// means.
fn merge_apps(installed: Vec<FlatpakApp>, available: Vec<FlatpakApp>) -> Vec<FlatpakApp> {
    let installed_refs: std::collections::BTreeSet<_> = installed
        .iter()
        .map(|app| (app.id.clone(), app.branch.clone(), app.arch.clone()))
        .collect();
    let mut apps = BTreeMap::new();
    for app in installed
        .into_iter()
        .chain(available.into_iter().filter(|app| {
            !installed_refs.contains(&(app.id.clone(), app.branch.clone(), app.arch.clone()))
        }))
    {
        apps.entry((
            app.id.clone(),
            app.branch.clone(),
            app.arch.clone(),
            app.remote.clone(),
        ))
        .or_insert(app);
    }
    apps.into_values().collect()
}

/// The full ref `app/<id>/<arch>/<branch>` when both are known, so a foreign
/// architecture or two installed arches are never confused. Otherwise
/// `<id>//<branch>`, a partial ref Flatpak resolves for the current arch.
fn app_ref(app: &FlatpakApp) -> String {
    if !app.arch.is_empty() && !app.branch.is_empty() {
        format!("app/{}/{}/{}", app.id, app.arch, app.branch)
    } else if app.branch.is_empty() {
        app.id.clone()
    } else {
        format!("{}//{}", app.id, app.branch)
    }
}

pub fn install_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_INSTALL {} {}", app.remote, app_ref(app))
}

pub fn update_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_UPDATE {}", app_ref(app))
}

pub fn remove_command(app: &FlatpakApp) -> String {
    format!("FLATPAK_REMOVE {}", app_ref(app))
}

/// One load's result. `warnings` lists the parts that failed without
/// failing the whole load (an unreachable remote, say), so installed apps
/// stay visible and manageable.
#[derive(Debug, Default)]
pub struct Catalogue {
    pub apps: Vec<FlatpakApp>,
    pub warnings: Vec<String>,
    /// Every configured remote, including ones with no apps listed yet, so a
    /// cold (never refreshed) remote can still have its metadata fetched.
    pub remotes: Vec<String>,
    /// Remotes that could not be listed because the installation holds no
    /// cached summary for them. Flatpak deletes it when the installation's
    /// last app is uninstalled; refreshing the remote downloads it again.
    pub uncached: Vec<String>,
}

/// Flatpak's error when `remote-ls --cached` finds no summary on disk.
const NO_CACHED_SUMMARY: &str = "No cached summary for remote";

/// A load's catalogue, plus the remotes whose AppStream data is missing or
/// stale and worth refreshing afterwards.
fn load_apps(scope: FlatpakScope) -> (Result<Catalogue, String>, Vec<String>) {
    match load_apps_with(scope, query) {
        Ok(mut catalogue) => {
            let mut stale = attach_appstream(&mut catalogue.apps, &catalogue.remotes, scope, query);
            for remote in &catalogue.uncached {
                if !stale.contains(remote) {
                    stale.push(remote.clone());
                }
            }
            (Ok(catalogue), stale)
        }
        Err(e) => (Err(e), Vec::new()),
    }
}

/// Downloads `remotes`' AppStream data; true if any of it changed.
fn refresh_appstream(scope: FlatpakScope, remotes: &[String]) -> bool {
    let mut refreshed = false;
    for remote in remotes {
        match query(&["update", scope.flag(), "--appstream", "--", remote]) {
            Ok(_) => refreshed = true,
            Err(e) => eprintln!("caerus: could not refresh AppStream data for {remote}: {e}"),
        }
    }
    refreshed
}

/// AppStream data older than this is refreshed (after the catalogue is
/// shown, never before).
/// A remote whose AppStream refresh was attempted is not tried again sooner.
const REFRESH_RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

const APPSTREAM_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// The directory of `scope`'s Flatpak installation.
fn installation_dir(scope: FlatpakScope) -> Option<std::path::PathBuf> {
    let (var, fallback) = match scope {
        FlatpakScope::User => ("FLATPAK_USER_DIR", None),
        FlatpakScope::System => ("FLATPAK_SYSTEM_DIR", Some("/var/lib/flatpak")),
    };
    std::env::var_os(var)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| match fallback {
            Some(path) => Some(path.into()),
            None => crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share")
                .map(|data| data.join("flatpak")),
        })
}

/// Gives each app its remote's AppStream details (summary, icon,
/// categories…) from the data already on disk; never touches the network.
/// Returns the remotes whose data is missing or a week old, for the worker
/// to refresh once the catalogue is shown. Best effort: a remote without
/// usable data just leaves its apps without details, and is logged rather
/// than reported as a catalogue warning, since every app is still listed
/// and manageable.
fn attach_appstream(
    apps: &mut [FlatpakApp],
    configured: &[String],
    scope: FlatpakScope,
    query: impl Fn(&[&str]) -> Result<String, String>,
) -> Vec<String> {
    use crate::backend::flatpak_appstream as appstream;
    let Some(installation) = installation_dir(scope) else {
        return Vec::new();
    };
    let arch = match query(&["--default-arch"]) {
        Ok(arch) if !arch.trim().is_empty() => arch.trim().to_string(),
        _ => return Vec::new(),
    };
    let mut stale = Vec::new();
    let remotes: std::collections::BTreeSet<String> = apps
        .iter()
        .map(|app| app.remote.clone())
        .chain(configured.iter().cloned())
        .collect();
    let mut details = std::collections::HashMap::new();
    for remote in remotes.iter().filter(|r| !r.is_empty()) {
        let dir = appstream::appstream_dir(&installation, remote, &arch);
        if appstream::is_stale(&dir, APPSTREAM_MAX_AGE) {
            stale.push(remote.clone());
        }
        match appstream::load(&dir) {
            Ok(catalogue) => {
                details.insert(remote.clone(), catalogue);
            }
            Err(e) => eprintln!("caerus: {e}"),
        }
    }
    for app in apps {
        app.meta = details
            .get(&app.remote)
            .and_then(|catalogue| catalogue.get(&app.id))
            .cloned();
    }
    stale
}

/// Only listing the installed apps is fatal; listing remotes, or any one
/// remote's catalogue, failing becomes a warning instead.
fn load_apps_with(
    scope: FlatpakScope,
    query: impl Fn(&[&str]) -> Result<String, String>,
) -> Result<Catalogue, String> {
    let scope_flag = scope.flag();
    let installed = parse_flatpak_list(&query(&[
        "list",
        scope_flag,
        "--app",
        "--columns=application:full,name:full,version:full,branch:full,arch:full,origin:full,size",
    ])?);
    let mut warnings = Vec::new();
    let remotes = query(&["remotes", scope_flag, "--columns=name:full"]).unwrap_or_else(|e| {
        warnings.push(e);
        String::new()
    });
    let mut available = Vec::new();
    let mut uncached = Vec::new();
    let remote_names: Vec<String> = remotes
        .lines()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    for remote in remote_names.iter().map(String::as_str) {
        match query(&[
            "remote-ls",
            scope_flag,
            "--app",
            "--cached",
            "--columns=application:full,name:full,version:full,branch:full,arch:full,installed-size",
            "--",
            remote,
        ]) {
            Ok(output) => available.extend(parse_remote_ls(remote, &output)),
            Err(e) => {
                if e.contains(NO_CACHED_SUMMARY) {
                    uncached.push(remote.to_owned());
                }
                warnings.push(e);
            }
        }
    }
    for warning in &warnings {
        eprintln!("caerus: {warning}");
    }
    Ok(Catalogue {
        apps: merge_apps(installed, available),
        warnings,
        remotes: remote_names,
        uncached,
    })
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

/// What the worker sends back.
enum Reply {
    /// A load request's answer.
    Loaded(FlatpakScope, Result<Catalogue, String>),
    /// AppStream data for this scope was refreshed after a load; worth
    /// loading again to pick up the new details.
    Refreshed(FlatpakScope),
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
    warnings: RefCell<Vec<String>>,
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
                // When each remote was last tried: a failing download is not
                // retried on every reload, but is again after a pause.
                let mut tried: std::collections::HashMap<
                    (FlatpakScope, String),
                    std::time::Instant,
                > = std::collections::HashMap::new();
                while let Ok(scope) = requests.recv() {
                    let (result, stale) = load_apps(scope);
                    // The catalogue first: refreshing AppStream data goes
                    // over the network and must not hold up the list.
                    if results.send(Reply::Loaded(scope, result)).is_err() {
                        break;
                    }
                    let stale: Vec<_> = stale
                        .into_iter()
                        .filter(|remote| {
                            let now = std::time::Instant::now();
                            let due = tried
                                .get(&(scope, remote.clone()))
                                .is_none_or(|at| now.duration_since(*at) > REFRESH_RETRY_AFTER);
                            if due {
                                tried.insert((scope, remote.clone()), now);
                            }
                            due
                        })
                        .collect();
                    if !stale.is_empty()
                        && refresh_appstream(scope, &stale)
                        && results.send(Reply::Refreshed(scope)).is_err()
                    {
                        break;
                    }
                }
            });
        let inner = Rc::new(Inner {
            list: gio::ListStore::new::<FlatpakAppObject>(),
            scheduler: RefCell::new(LoadScheduler::default()),
            error: RefCell::new(None),
            warnings: RefCell::new(Vec::new()),
            scope: Cell::new(initial_scope),
            reload,
            on_update: RefCell::new(Vec::new()),
        });
        let weak = Rc::downgrade(&inner);
        glib::source::timeout_add_local(Duration::from_millis(30), move || {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            while let Ok(reply) = replies.try_recv() {
                let (reply_scope, result) = match reply {
                    Reply::Loaded(scope, result) => (scope, result),
                    // New details on disk: reload the scope they are for,
                    // through the scheduler like any other reload.
                    Reply::Refreshed(scope) => {
                        if scope == inner.scope.get() && inner.scheduler.borrow_mut().request() {
                            send_load_request(&inner);
                        }
                        continue;
                    }
                };
                let action = inner
                    .scheduler
                    .borrow_mut()
                    .reply(reply_scope == inner.scope.get());
                if action.apply {
                    match result {
                        Ok(catalogue) => {
                            inner.error.replace(None);
                            inner.warnings.replace(catalogue.warnings);
                            let objects: Vec<_> = catalogue
                                .apps
                                .into_iter()
                                .map(FlatpakAppObject::new)
                                .collect();
                            inner.list.splice(0, inner.list.n_items(), &objects);
                        }
                        Err(error) => {
                            eprintln!("caerus: {error}");
                            inner.warnings.replace(Vec::new());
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

    /// A store without a worker, for tests: `answer` ends its loads.
    #[cfg(test)]
    pub fn fixture() -> Self {
        let (reload, requests) = mpsc::channel();
        std::mem::forget(requests);
        Self {
            inner: Rc::new(Inner {
                list: gio::ListStore::new::<FlatpakAppObject>(),
                scheduler: RefCell::default(),
                error: RefCell::default(),
                warnings: RefCell::default(),
                scope: Cell::new(FlatpakScope::System),
                reload,
                on_update: RefCell::default(),
            }),
        }
    }

    #[cfg(test)]
    pub fn answer(&self, result: Result<Vec<FlatpakApp>, &str>) {
        self.inner.scheduler.replace(LoadScheduler::default());
        self.inner
            .error
            .replace(result.clone().err().map(str::to_string));
        if let Ok(apps) = result {
            let apps: Vec<_> = apps.into_iter().map(FlatpakAppObject::new).collect();
            self.inner.list.splice(0, self.inner.list.n_items(), &apps);
        }
        notify(&self.inner);
    }

    pub fn list(&self) -> gio::ListStore {
        self.inner.list.clone()
    }

    /// Switches which installation (user vs. system) subsequent loads query,
    /// and reloads immediately against the new scope. The other installation's
    /// apps go at once: an action on them would now act on this one.
    pub fn set_scope(&self, scope: FlatpakScope) {
        if self.inner.scope.replace(scope) != scope {
            self.inner.list.remove_all();
        }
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

    /// Parts of the most recent successful load that failed without
    /// failing it (an unreachable remote's catalogue, say).
    pub fn warnings(&self) -> Vec<String> {
        self.inner.warnings.borrow().clone()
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
    fn flatpak_command_output_is_parseable() {
        let command = command();
        assert_eq!(command.get_program(), "flatpak");
        let envs: Vec<_> = command.get_envs().collect();
        assert!(envs.contains(&("LC_ALL".as_ref(), Some("C".as_ref()))));
        assert!(envs.contains(&("G_MESSAGES_DEBUG".as_ref(), None)));
    }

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

    /// A fake `flatpak` for `load_apps_with`: answers `list` with one
    /// installed app, `remotes` with `remotes`, and `remote-ls` for each
    /// remote from `listings` (a missing entry fails, like an unreachable
    /// remote with no cache).
    fn fake_query<'a>(
        remotes: Result<&'a str, &'a str>,
        listings: &'a [(&'a str, &'a str)],
    ) -> impl Fn(&[&str]) -> Result<String, String> + 'a {
        move |args: &[&str]| match args[0] {
            "list" => {
                Ok("org.example.Installed\tInstalled\t1\tstable\tx86_64\tflathub\t1\n".into())
            }
            "remotes" => remotes.map(String::from).map_err(String::from),
            "remote-ls" => {
                let remote = *args.last().unwrap();
                listings
                    .iter()
                    .find(|(name, _)| *name == remote)
                    .map(|(_, out)| (*out).to_string())
                    .ok_or_else(|| format!("flatpak remote-ls {remote} failed: unreachable"))
            }
            other => panic!("unexpected flatpak subcommand {other}"),
        }
    }

    #[test]
    fn one_unreachable_remote_keeps_installed_apps_and_other_remotes() {
        let listings = [(
            "flathub",
            "org.example.Other\tOther\t1\tstable\tx86_64\t3\n",
        )];
        let catalogue = load_apps_with(
            FlatpakScope::User,
            fake_query(Ok("flathub\nbroken\n"), &listings),
        )
        .expect("a partial failure must not fail the whole load");
        let ids: Vec<_> = catalogue.apps.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["org.example.Installed", "org.example.Other"]);
        assert_eq!(catalogue.warnings.len(), 1);
        assert!(
            catalogue.warnings[0].contains("broken"),
            "{:?}",
            catalogue.warnings
        );
    }

    #[test]
    fn failing_remote_listing_still_shows_installed_apps() {
        let catalogue = load_apps_with(FlatpakScope::User, fake_query(Err("no remotes"), &[]))
            .expect("installed apps must still load");
        assert_eq!(catalogue.apps.len(), 1);
        assert!(catalogue.apps[0].installed);
        assert_eq!(catalogue.warnings.len(), 1);
    }

    #[test]
    fn same_id_on_another_remote_or_branch_is_its_own_row() {
        let installed = parse_flatpak_list("org.example.App\tApp\t1\tstable\tx86_64\tflathub\t1\n");
        let mut available =
            parse_remote_ls("flathub", "org.example.App\tApp\t1\tstable\tx86_64\t1\n");
        available.extend(parse_remote_ls(
            "flathub-beta",
            "org.example.App\tApp\t2\tbeta\tx86_64\t1\n",
        ));
        let apps = merge_apps(installed, available);
        assert_eq!(apps.len(), 2, "{apps:?}");
        assert!(apps.iter().any(|a| a.installed && a.remote == "flathub"));
        assert!(apps
            .iter()
            .any(|a| !a.installed && a.remote == "flathub-beta" && a.branch == "beta"));
    }

    #[test]
    fn commands_carry_the_rows_remote_and_branch() {
        let app = FlatpakApp {
            id: "org.example.App".into(),
            branch: "beta".into(),
            remote: "flathub-beta".into(),
            ..FlatpakApp::default()
        };
        assert_eq!(
            install_command(&app),
            "FLATPAK_INSTALL flathub-beta org.example.App//beta"
        );
        assert_eq!(update_command(&app), "FLATPAK_UPDATE org.example.App//beta");
        assert_eq!(remove_command(&app), "FLATPAK_REMOVE org.example.App//beta");
        let no_branch = FlatpakApp {
            branch: String::new(),
            ..app
        };
        assert_eq!(remove_command(&no_branch), "FLATPAK_REMOVE org.example.App");
    }

    #[test]
    fn formatted_sizes_empty_versions_and_malformed_rows() {
        let apps = parse_flatpak_list(
            "org.example.App\tExample\t\tstable\tx86_64\tflathub\t45.0 MB\ninvalid\n",
        );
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
        let installed =
            parse_flatpak_list("org.example.App\tInstalled\t1\tstable\tx86_64\tlocal\t1\n");
        let available = parse_remote_ls(
            "flathub",
            "org.example.App\tAvailable\t2\tstable\tx86_64\t2\norg.example.Other\tOther\t1\tstable\tx86_64\t3\n",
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
    fn the_same_app_in_two_architectures_stays_two_rows_with_full_refs() {
        let installed = parse_flatpak_list(
            "org.example.App\tApp\t1\tstable\tx86_64\tflathub\t1\n\
             org.example.App\tApp\t1\tstable\taarch64\tflathub\t1\n",
        );
        let apps = merge_apps(installed, Vec::new());
        assert_eq!(apps.len(), 2);
        let removals: Vec<_> = apps.iter().map(remove_command).collect();
        assert!(removals.contains(&"FLATPAK_REMOVE app/org.example.App/x86_64/stable".to_string()));
        assert!(removals.contains(&"FLATPAK_REMOVE app/org.example.App/aarch64/stable".to_string()));
    }

    #[test]
    fn a_remote_without_a_cached_summary_is_marked_for_refresh() {
        let catalogue = load_apps_with(FlatpakScope::User, |args| match args[0] {
            "remotes" => Ok("flathub\nother\n".into()),
            "remote-ls" if args.last() == Some(&"flathub") => Err(
                "flatpak remote-ls failed: error: Unable to load summary from remote flathub: \
                 No cached summary for remote 'flathub'"
                    .into(),
            ),
            "remote-ls" => Err("flatpak remote-ls failed: unreachable".into()),
            _ => Ok(String::new()),
        })
        .unwrap();
        assert_eq!(catalogue.uncached, ["flathub"]);
        assert_eq!(catalogue.warnings.len(), 2);
    }

    #[test]
    fn a_configured_remote_with_no_cached_apps_is_still_reported() {
        let catalogue = load_apps_with(FlatpakScope::User, |args| match args[0] {
            "remotes" => Ok("flathub\n".into()),
            _ => Ok(String::new()),
        })
        .unwrap();
        assert!(catalogue.apps.is_empty());
        assert_eq!(catalogue.remotes, ["flathub"]);
    }

    #[test]
    fn parse_flatpak_list_reads_installed_apps() {
        let apps = parse_flatpak_list(
            "org.example.App\tExample App\t1.2.3\tstable\tx86_64\tflathub\t45000000\n",
        );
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
            "org.example.Other\tOther App\t2.0\tstable\tx86_64\t10000000\n",
        );
        assert_eq!(apps.len(), 1);
        assert!(!apps[0].installed);
        assert_eq!(apps[0].remote, "flathub");
    }

    /// Loads this machine's real user catalogue through the `flatpak` CLI.
    /// Read-only: loading never refreshes AppStream data itself.
    #[test]
    #[ignore = "runs the real flatpak CLI against the user installation; run with --ignored"]
    fn real_user_catalogue_gets_appstream_details() {
        if !flatpak_available() {
            return;
        }
        let (catalogue, _stale) = load_apps(FlatpakScope::User);
        let catalogue = catalogue.unwrap();
        let with_details = catalogue.apps.iter().filter(|a| a.meta.is_some()).count();
        eprintln!("{} apps, {with_details} with details", catalogue.apps.len());
        if !catalogue.apps.is_empty() {
            assert!(
                with_details * 2 > catalogue.apps.len(),
                "most apps get details"
            );
        }
    }
}
