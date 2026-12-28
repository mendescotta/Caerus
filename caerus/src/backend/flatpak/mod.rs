// SPDX-License-Identifier: GPL-3.0-or-later
//! Read-only Flatpak catalogue. All CLI queries explicitly select an installation.

mod catalogue;
mod command;
mod parse;
mod schedule;
#[cfg(test)]
mod tests;

use crate::backend::flatpak_session::FlatpakScope;
pub use catalogue::Catalogue;
use catalogue::{load_apps, refresh_appstream, REFRESH_RETRY_AFTER};
pub use command::{command, flatpak_available, install_command, remove_command, update_command};
use gio::prelude::*;
use glib::subclass::prelude::*;
pub use parse::{parse_flatpak_list, parse_remote_ls};
use schedule::{LoadScheduler, Reply};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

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

mod imp {
    use super::{FlatpakApp, RefCell};
    use glib::subclass::prelude::*;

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
