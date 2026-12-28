// SPDX-License-Identifier: GPL-3.0-or-later

mod marks;
mod queries;

pub use crate::backend::xbps::compare_versions;

use crate::backend::package::{Package, PackageExtraInfo, PackageObject, PkgMark, PkgState};
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use gio::prelude::*;
use marks::mark_is_valid_for_state;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

pub enum LoadResult {
    Ok(Vec<Package>),
    /// Installed packages are current, but repository candidate data is incomplete.
    #[cfg(feature = "xbps")]
    Partial(Vec<Package>, String),
    Err(String),
}

pub(super) enum Cmd {
    Reload,
    GetDeps(String, mpsc::Sender<Option<Vec<String>>>),
    GetRdeps(String, mpsc::Sender<Option<Vec<String>>>),
    GetFiles(String, mpsc::Sender<Option<Vec<String>>>),
    GetExtraInfo(String, mpsc::Sender<Option<PackageExtraInfo>>),
    GetMissingDeps(
        String,
        HashMap<String, PkgState>,
        mpsc::Sender<Option<Vec<String>>>,
    ),
    GetRdepsTransitiveMany(Vec<String>, mpsc::Sender<Option<Vec<(String, String)>>>),
    PreviewTransaction(
        Vec<PreviewOp>,
        mpsc::Sender<Result<TransactionPreview, TransactionError>>,
    ),
    Shutdown,
}

pub fn package_obj_at(list: &gio::ListStore, i: u32) -> Option<PackageObject> {
    let obj = list.item(i)?;
    let Ok(po) = obj.downcast::<PackageObject>() else {
        eprintln!("caerus: expected PackageObject in ListStore at index {i}");
        return None;
    };
    Some(po)
}

type LoadStartedCbs = RefCell<Vec<Box<dyn Fn()>>>;

type LoadFinishedCbs = RefCell<Vec<Box<dyn Fn(u32)>>>;

type LoadErrorCbs = RefCell<Vec<Box<dyn Fn(&str)>>>;

type NextLoadCb = RefCell<Option<Box<dyn FnOnce(Result<(), String>)>>>;

struct Inner {
    list: gio::ListStore,
    loading: Cell<bool>,
    loaded: Cell<bool>,
    candidate_warning: RefCell<Option<String>>,
    cmd_tx: mpsc::Sender<Cmd>,
    on_load_started: LoadStartedCbs,
    on_load_finished: LoadFinishedCbs,
    on_load_error: LoadErrorCbs,
    on_load_warning: LoadErrorCbs,
    next_load_cb: NextLoadCb,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The worker may have ended already.
        let _ = self.cmd_tx.send(Cmd::Shutdown);
    }
}

#[derive(Clone)]
pub struct PackageStore {
    inner: Rc<Inner>,
}

impl Default for PackageStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PackageStore {
    pub fn new() -> Self {
        Self::with_worker(crate::backend::xbps::run_worker)
    }

    fn with_worker(
        worker: impl FnOnce(mpsc::Receiver<Cmd>, mpsc::Sender<LoadResult>) + Send + 'static,
    ) -> Self {
        let list = gio::ListStore::new::<PackageObject>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (result_tx, result_rx) = mpsc::channel::<LoadResult>();

        // A failed spawn drops both channel ends held by the closure; the
        // first load then reports "worker stopped" instead of panicking.
        if let Err(e) = thread::Builder::new()
            .name("caerus-xbps-worker".into())
            .spawn(move || worker(cmd_rx, result_tx))
        {
            eprintln!("caerus: could not start the package worker: {e}");
        }

        let inner = Rc::new(Inner {
            list,
            loading: Cell::new(false),
            loaded: Cell::new(false),
            candidate_warning: RefCell::new(None),
            cmd_tx,
            on_load_started: RefCell::new(Vec::new()),
            on_load_finished: RefCell::new(Vec::new()),
            on_load_error: RefCell::new(Vec::new()),
            on_load_warning: RefCell::new(Vec::new()),
            next_load_cb: RefCell::new(None),
        });

        {
            let inner_weak = Rc::downgrade(&inner);
            glib::source::timeout_add_local(Duration::from_millis(30), move || {
                let Some(inner) = inner_weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                loop {
                    let result = match result_rx.try_recv() {
                        Ok(result) => result,
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            // The worker is gone: settle a pending load once
                            // instead of leaving the window disabled.
                            if inner.loading.replace(false) {
                                let msg = "the package worker stopped unexpectedly";
                                for cb in inner.on_load_error.borrow().iter() {
                                    cb(msg);
                                }
                                if let Some(cb) = inner.next_load_cb.borrow_mut().take() {
                                    cb(Err(msg.to_string()));
                                }
                            }
                            return glib::ControlFlow::Break;
                        }
                    };
                    inner.loading.set(false);
                    let next_load_cb = inner.next_load_cb.borrow_mut().take();
                    #[cfg(feature = "xbps")]
                    let (result, warning) = match result {
                        LoadResult::Partial(packages, warning) => {
                            (LoadResult::Ok(packages), Some(warning))
                        }
                        other => (other, None),
                    };
                    #[cfg(not(feature = "xbps"))]
                    let warning: Option<String> = None;
                    match result {
                        LoadResult::Ok(packages) => {
                            *inner.candidate_warning.borrow_mut() = warning.clone();
                            let n = packages.len() as u32;
                            crate::startup::trace(format_args!("worker returned {n} packages"));

                            let mut old_marks: HashMap<String, PkgMark> = HashMap::new();
                            let old_n = inner.list.n_items();
                            for i in 0..old_n {
                                if let Some(obj_ref) = package_obj_at(&inner.list, i) {
                                    let p = obj_ref.pkg();
                                    if p.mark != PkgMark::None {
                                        old_marks.insert(p.name.clone(), p.mark);
                                    }
                                }
                            }

                            let objects: Vec<PackageObject> = packages
                                .into_iter()
                                .map(|mut pkg| {
                                    if let Some(&mark) = old_marks.get(&pkg.name) {
                                        if (warning.is_none()
                                            || !matches!(mark, PkgMark::Install | PkgMark::Upgrade))
                                            && mark_is_valid_for_state(mark, pkg.state)
                                        {
                                            pkg.mark = mark;
                                        }
                                    }
                                    PackageObject::new(pkg)
                                })
                                .collect();
                            crate::startup::trace("package objects constructed");
                            inner.list.splice(0, old_n, &objects);
                            crate::startup::trace("package model published");
                            inner.loaded.set(true);
                            for cb in inner.on_load_finished.borrow().iter() {
                                cb(n);
                            }
                            if let Some(warning) = &warning {
                                for cb in inner.on_load_warning.borrow().iter() {
                                    cb(warning);
                                }
                            }
                            if let Some(cb) = next_load_cb {
                                cb(Ok(()));
                            }
                        }
                        #[cfg(feature = "xbps")]
                        LoadResult::Partial(..) => unreachable!("converted above"),
                        LoadResult::Err(msg) => {
                            for cb in inner.on_load_error.borrow().iter() {
                                cb(&msg);
                            }
                            if let Some(cb) = next_load_cb {
                                cb(Err(msg));
                            }
                        }
                    }
                }
                glib::ControlFlow::Continue
            });
        }

        Self { inner }
    }

    #[cfg(all(test, feature = "xbps"))]
    pub(crate) fn partial_inventory_fixture(
        partial: Vec<Package>,
        recovered: Vec<Package>,
    ) -> Self {
        Self::with_worker(move |commands, results| {
            let mut snapshots = [
                LoadResult::Partial(partial, "Fixture repository unavailable.".into()),
                LoadResult::Ok(recovered),
            ]
            .into_iter();
            while let Ok(Cmd::Reload) = commands.recv() {
                let Some(snapshot) = snapshots.next() else {
                    break;
                };
                // Fails only if nobody listens any more.
                let _ = results.send(snapshot);
            }
        })
    }

    /// A store whose worker answers every reload with `packages`.
    #[cfg(all(test, feature = "xbps"))]
    pub(crate) fn repeating_fixture(packages: Vec<Package>) -> Self {
        Self::with_worker(move |commands, results| {
            while let Ok(Cmd::Reload) = commands.recv() {
                if results.send(LoadResult::Ok(packages.clone())).is_err() {
                    break;
                }
            }
        })
    }

    pub fn list(&self) -> gio::ListStore {
        self.inner.list.clone()
    }

    /// Whether a package database reload is in progress.
    pub fn is_loading(&self) -> bool {
        self.inner.loading.get()
    }

    /// An incomplete repository inventory blocks decisions that need candidates.
    pub fn candidate_warning(&self) -> Option<String> {
        self.inner.candidate_warning.borrow().clone()
    }

    pub fn connect_load_started(&self, f: impl Fn() + 'static) {
        self.inner.on_load_started.borrow_mut().push(Box::new(f));
    }
    pub fn connect_load_finished(&self, f: impl Fn(u32) + 'static) {
        self.inner.on_load_finished.borrow_mut().push(Box::new(f));
    }
    /// The inventory loaded but incomplete; the list stays usable.
    pub fn connect_load_warning(&self, f: impl Fn(&str) + 'static) {
        self.inner.on_load_warning.borrow_mut().push(Box::new(f));
    }
    pub fn connect_load_error(&self, f: impl Fn(&str) + 'static) {
        self.inner.on_load_error.borrow_mut().push(Box::new(f));
    }

    pub fn load_async(&self) {
        self.start_load();
    }

    /// Reloads packages and calls `cb` after the list has been replaced or an
    /// error has been reported. An already-running reload fails this request.
    pub fn load_async_with_result(&self, cb: impl FnOnce(Result<(), String>) + 'static) {
        if self.inner.loading.get() {
            cb(Err("package database is already loading".to_string()));
            return;
        }
        *self.inner.next_load_cb.borrow_mut() = Some(Box::new(cb));
        self.start_load();
    }

    fn start_load(&self) {
        if self.inner.loading.get() {
            return;
        }
        self.inner.loading.set(true);
        for cb in self.inner.on_load_started.borrow().iter() {
            cb();
        }
        if self.inner.cmd_tx.send(Cmd::Reload).is_err() {
            self.inner.loading.set(false);
            // Load-started handlers already disabled the UI: tell the error
            // handlers too so they re-enable it.
            let msg = "package database worker stopped";
            for cb in self.inner.on_load_error.borrow().iter() {
                cb(msg);
            }
            let cb = self.inner.next_load_cb.borrow_mut().take();
            if let Some(cb) = cb {
                cb(Err(msg.to_string()));
            }
        }
    }

    fn for_each<F: FnMut(&PackageObject)>(&self, mut f: F) {
        let n = self.inner.list.n_items();
        for i in 0..n {
            if let Some(obj) = package_obj_at(&self.inner.list, i) {
                f(&obj);
            }
        }
    }

    /// The first package named `pkgname`, found without visiting the rest.
    fn find_object(&self, pkgname: &str) -> Option<PackageObject> {
        (0..self.inner.list.n_items())
            .filter_map(|i| package_obj_at(&self.inner.list, i))
            .find(|o| o.name() == pkgname)
    }

    pub fn state_and_mark(&self, pkgname: &str) -> Option<(PkgState, PkgMark)> {
        self.find_object(pkgname).map(|o| {
            let p = o.pkg();
            (p.state, p.mark)
        })
    }

    /// Current copy of one package, or `None` once it is gone from the list.
    pub fn package(&self, pkgname: &str) -> Option<Package> {
        self.find_object(pkgname).map(|o| o.pkg().clone())
    }

    /// State and mark of just the named packages, without copying the rest.
    pub fn states_and_marks_of(
        &self,
        names: &HashSet<String>,
    ) -> HashMap<String, (PkgState, PkgMark)> {
        let mut out = HashMap::new();
        self.for_each(|o| {
            let p = o.pkg();
            if names.contains(&p.name) {
                out.insert(p.name.clone(), (p.state, p.mark));
            }
        });
        out
    }

    pub fn state_and_mark_snapshot(&self) -> HashMap<String, (PkgState, PkgMark)> {
        let mut out = HashMap::new();
        self.for_each(|o| {
            let p = o.pkg();
            out.insert(p.name.clone(), (p.state, p.mark));
        });
        out
    }

    pub fn snapshot_objects_for(&self, names: &HashSet<String>) -> HashMap<String, PackageObject> {
        let mut out = HashMap::new();
        self.for_each(|o| {
            let p = o.pkg();
            if names.contains(&p.name) {
                out.insert(p.name.clone(), o.clone());
            }
        });
        out
    }

    pub fn upgradable_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.for_each(|o| {
            if o.pkg().state == PkgState::Upgradable {
                out.push(o.name());
            }
        });
        out
    }
    pub fn held_back_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        self.for_each(|o| {
            if o.pkg().is_held_back() {
                out.push(o.name());
            }
        });
        out
    }
}
