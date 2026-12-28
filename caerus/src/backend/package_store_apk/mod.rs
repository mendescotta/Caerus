// SPDX-License-Identifier: GPL-3.0-or-later

#[cfg(test)]
mod dependency_tests;
mod details;
mod inventory;
mod preview;
#[cfg(test)]
mod tests;
mod version;
mod worker;

use crate::backend::package::{Package, PackageExtraInfo, PackageObject, PkgMark, PkgState};
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use gio::prelude::*;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
pub use version::compare_versions;
use worker::{worker, Cmd, ResultMsg};

type LoadCb = Box<dyn Fn(&str)>;

type LoadFinishedCb = Box<dyn Fn(u32)>;

type NextLoadCb = RefCell<Option<Box<dyn FnOnce(Result<(), String>)>>>;

struct Inner {
    list: gio::ListStore,
    loading: Cell<bool>,
    tx: mpsc::Sender<Cmd>,
    rx: RefCell<mpsc::Receiver<ResultMsg>>,
    started: RefCell<Vec<Box<dyn Fn()>>>,
    finished: RefCell<Vec<LoadFinishedCb>>,
    errors: RefCell<Vec<LoadCb>>,
    next_load_cb: NextLoadCb,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The worker may have ended already.
        let _ = self.tx.send(Cmd::Stop);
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
        let list = gio::ListStore::new::<PackageObject>();
        let (tx, rx) = mpsc::channel();
        let (out, results) = mpsc::channel();
        // A failed spawn drops the channel ends held by the closure; the first
        // load then reports a stopped worker instead of panicking.
        if let Err(e) = thread::Builder::new()
            .name("caerus-apk-worker".into())
            .spawn(move || worker(rx, out))
        {
            eprintln!("caerus: could not start the apk worker: {e}");
        }
        let inner = Rc::new(Inner {
            list,
            loading: Cell::new(false),
            tx,
            rx: RefCell::new(results),
            started: RefCell::new(Vec::new()),
            finished: RefCell::new(Vec::new()),
            errors: RefCell::new(Vec::new()),
            next_load_cb: RefCell::new(None),
        });
        let weak = Rc::downgrade(&inner);
        glib::source::timeout_add_local(Duration::from_millis(30), move || {
            let Some(i) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            loop {
                let r = i.rx.borrow().try_recv();
                match r {
                    Ok(ResultMsg::Packages(Ok(mut ps))) => {
                        i.loading.set(false);
                        let mut marks = HashMap::new();
                        for x in 0..i.list.n_items() {
                            if let Some(o) = package_obj_at(&i.list, x) {
                                let p = o.pkg();
                                if p.mark != PkgMark::None {
                                    marks.insert(p.name.clone(), p.mark);
                                }
                            }
                        }
                        for p in &mut ps {
                            if let Some(m) = marks.get(&p.name) {
                                if mark_valid(*m, p.state) {
                                    p.mark = *m;
                                }
                            }
                        }
                        let objects = ps.into_iter().map(PackageObject::new).collect::<Vec<_>>();
                        let n = objects.len() as u32;
                        i.list.splice(0, i.list.n_items(), &objects);
                        for cb in i.finished.borrow().iter() {
                            cb(n);
                        }
                        let next = i.next_load_cb.borrow_mut().take();
                        if let Some(cb) = next {
                            cb(Ok(()));
                        }
                    }
                    Ok(ResultMsg::Packages(Err(e))) => {
                        i.loading.set(false);
                        for cb in i.errors.borrow().iter() {
                            cb(&e);
                        }
                        let next = i.next_load_cb.borrow_mut().take();
                        if let Some(cb) = next {
                            cb(Err(e));
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // The worker is gone: settle a pending load once.
                        if i.loading.replace(false) {
                            let msg = "the package worker stopped unexpectedly";
                            for cb in i.errors.borrow().iter() {
                                cb(msg);
                            }
                            if let Some(cb) = i.next_load_cb.borrow_mut().take() {
                                cb(Err(msg.to_string()));
                            }
                        }
                        return glib::ControlFlow::Break;
                    }
                }
            }
            glib::ControlFlow::Continue
        });
        Self { inner }
    }
    pub fn list(&self) -> gio::ListStore {
        self.inner.list.clone()
    }
    // APK publishes the inventory only when all required queries complete.
    pub fn candidate_warning(&self) -> Option<String> {
        None
    }

    pub fn allows_mark(&self, _mark: PkgMark) -> bool {
        true
    }

    pub fn connect_load_started(&self, f: impl Fn() + 'static) {
        self.inner.started.borrow_mut().push(Box::new(f));
    }
    pub fn connect_load_finished(&self, f: impl Fn(u32) + 'static) {
        self.inner.finished.borrow_mut().push(Box::new(f));
    }
    /// APK inventories are read in one query and never load partially.
    pub fn connect_load_warning(&self, _f: impl Fn(&str) + 'static) {}
    pub fn connect_load_error(&self, f: impl Fn(&str) + 'static) {
        self.inner.errors.borrow_mut().push(Box::new(f));
    }
    /// Whether a package database reload is in progress.
    pub fn is_loading(&self) -> bool {
        self.inner.loading.get()
    }
    pub fn load_async(&self) {
        if self.inner.loading.replace(true) {
            return;
        }
        for cb in self.inner.started.borrow().iter() {
            cb();
        }
        if self.inner.tx.send(Cmd::Reload).is_err() {
            self.inner.loading.set(false);
            let msg = "package database worker stopped";
            for cb in self.inner.errors.borrow().iter() {
                cb(msg);
            }
            let next = self.inner.next_load_cb.borrow_mut().take();
            if let Some(cb) = next {
                cb(Err(msg.to_string()));
            }
        }
    }
    /// Reloads packages and calls `cb` after the list has been replaced or an
    /// error has been reported. An already-running reload fails this request.
    pub fn load_async_with_result(&self, cb: impl FnOnce(Result<(), String>) + 'static) {
        if self.inner.loading.get() {
            cb(Err("package database is already loading".to_string()));
            return;
        }
        *self.inner.next_load_cb.borrow_mut() = Some(Box::new(cb));
        self.load_async();
    }
    /// Visits each package by borrow, stopping when `f` returns `false`:
    /// no per-package clone, and point lookups end at the match.
    fn scan(&self, mut f: impl FnMut(&Package) -> bool) {
        for i in 0..self.inner.list.n_items() {
            if let Some(o) = package_obj_at(&self.inner.list, i) {
                if !f(&o.pkg()) {
                    return;
                }
            }
        }
    }
    pub fn count_marked(&self) -> u32 {
        let mut n = 0;
        self.scan(|p| {
            n += u32::from(p.mark != PkgMark::None);
            true
        });
        n
    }
    pub fn upgradable_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        self.scan(|p| {
            if p.state == PkgState::Upgradable {
                names.push(p.name.clone());
            }
            true
        });
        names
    }
    pub fn held_back_names(&self) -> Vec<String> {
        Vec::new()
    }
    pub fn marked_names(&self, m: PkgMark) -> Vec<String> {
        let mut names = Vec::new();
        self.scan(|p| {
            if p.mark == m {
                names.push(p.name.clone());
            }
            true
        });
        names
    }
    pub fn state_and_mark(&self, n: &str) -> Option<(PkgState, PkgMark)> {
        let mut found = None;
        self.scan(|p| {
            if p.name == n {
                found = Some((p.state, p.mark));
                return false;
            }
            true
        });
        found
    }
    /// Current copy of one package, or `None` once it is gone from the list.
    pub fn package(&self, n: &str) -> Option<Package> {
        let mut found = None;
        self.scan(|p| {
            if p.name == n {
                found = Some(p.clone());
                return false;
            }
            true
        });
        found
    }
    /// State and mark of just the named packages, without copying the rest.
    pub fn states_and_marks_of(
        &self,
        names: &HashSet<String>,
    ) -> HashMap<String, (PkgState, PkgMark)> {
        let mut out = HashMap::new();
        self.scan(|p| {
            if names.contains(&p.name) {
                out.insert(p.name.clone(), (p.state, p.mark));
            }
            true
        });
        out
    }
    pub fn state_and_mark_snapshot(&self) -> HashMap<String, (PkgState, PkgMark)> {
        let mut out = HashMap::new();
        self.scan(|p| {
            out.insert(p.name.clone(), (p.state, p.mark));
            true
        });
        out
    }
    pub fn snapshot_objects_for(&self, names: &HashSet<String>) -> HashMap<String, PackageObject> {
        let mut h = HashMap::new();
        for x in 0..self.inner.list.n_items() {
            if let Some(o) = package_obj_at(&self.inner.list, x) {
                let name = o.name();
                if names.contains(&name) {
                    h.insert(name, o);
                }
            }
        }
        h
    }
    pub fn set_mark(&self, n: &str, m: PkgMark) {
        for x in 0..self.inner.list.n_items() {
            if let Some(o) = package_obj_at(&self.inner.list, x) {
                if o.name() == n {
                    let mut p = o.pkg().clone();
                    if mark_valid(m, p.state) {
                        p.mark = m;
                    }
                    self.inner.list.splice(x, 1, &[PackageObject::new(p)]);
                    break;
                }
            }
        }
    }
    pub fn set_marks(&self, names: &HashSet<String>, m: PkgMark) {
        for x in 0..self.inner.list.n_items() {
            if let Some(o) = package_obj_at(&self.inner.list, x) {
                if names.contains(&o.name()) {
                    let mut p = o.pkg().clone();
                    if mark_valid(m, p.state) {
                        p.mark = m;
                    }
                    self.inner.list.splice(x, 1, &[PackageObject::new(p)]);
                }
            }
        }
    }
    pub fn clear_all_marks(&self) {
        for x in 0..self.inner.list.n_items() {
            if let Some(o) = package_obj_at(&self.inner.list, x) {
                let mut p = o.pkg().clone();
                p.mark = PkgMark::None;
                self.inner.list.splice(x, 1, &[PackageObject::new(p)]);
            }
        }
    }
    fn request<T: Send + 'static>(
        &self,
        make: impl FnOnce(mpsc::Sender<Option<T>>) -> Cmd,
        f: impl FnOnce(Option<T>) + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        if self.inner.tx.send(make(tx)).is_err() {
            f(None);
            return;
        }
        let cb = Cell::new(Some(Box::new(f) as Box<dyn FnOnce(Option<T>)>));
        glib::source::timeout_add_local(Duration::from_millis(20), move || match rx.try_recv() {
            Ok(v) => {
                if let Some(f) = cb.take() {
                    f(v);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => {
                if let Some(f) = cb.take() {
                    f(None);
                }
                glib::ControlFlow::Break
            }
        });
    }
    pub fn get_deps_async(&self, n: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let n = n.to_owned();
        self.request(|r| Cmd::Deps(n, r), f);
    }
    pub fn get_rdeps_async(&self, n: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let n = n.to_owned();
        self.request(|r| Cmd::Rdeps(n, r), f);
    }
    pub fn get_files_async(&self, n: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let n = n.to_owned();
        self.request(|r| Cmd::Files(n, r), f);
    }
    pub fn get_extra_info_async(
        &self,
        n: &str,
        f: impl FnOnce(Option<PackageExtraInfo>) + 'static,
    ) {
        let n = n.to_owned();
        self.request(|r| Cmd::Extra(n, r), f);
    }
    pub fn get_missing_deps_async(&self, _n: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        self.request(Cmd::Missing, f);
    }
    pub fn get_rdeps_transitive_async(
        &self,
        n: &str,
        f: impl FnOnce(Option<Vec<(String, String)>>) + 'static,
    ) {
        self.get_rdeps_transitive_many_async(vec![n.to_owned()], f);
    }
    pub fn get_rdeps_transitive_many_async(
        &self,
        n: Vec<String>,
        f: impl FnOnce(Option<Vec<(String, String)>>) + 'static,
    ) {
        self.request(|r| Cmd::RdepsMany(n, r), f);
    }
    pub fn preview_transaction_async(
        &self,
        ops: Vec<PreviewOp>,
        f: impl FnOnce(Option<Result<TransactionPreview, TransactionError>>) + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        if self.inner.tx.send(Cmd::Preview(ops, tx)).is_err() {
            f(None);
            return;
        }
        let cb =
            Cell::new(Some(Box::new(f)
                as Box<
                    dyn FnOnce(Option<Result<TransactionPreview, TransactionError>>),
                >));
        glib::source::timeout_add_local(Duration::from_millis(20), move || match rx.try_recv() {
            Ok(v) => {
                if let Some(f) = cb.take() {
                    f(Some(v));
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(_) => {
                if let Some(f) = cb.take() {
                    f(None);
                }
                glib::ControlFlow::Break
            }
        });
    }
}

pub fn package_obj_at(l: &gio::ListStore, i: u32) -> Option<PackageObject> {
    l.item(i)?.downcast().ok()
}

fn mark_valid(m: PkgMark, s: PkgState) -> bool {
    match m {
        PkgMark::None => true,
        PkgMark::Install => s == PkgState::NotInstalled,
        PkgMark::Upgrade => s == PkgState::Upgradable,
        PkgMark::Remove => s != PkgState::NotInstalled,
        PkgMark::Purge => !cfg!(feature = "apk") && s != PkgState::NotInstalled,
    }
}

/// World constraints may include a repository tag or version operator.
fn world_names(world: &str) -> HashSet<String> {
    world
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split(['@', '<', '>', '=', '~', '!', ' ', '\t'])
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .filter(|name| !name.is_empty())
        .collect()
}
