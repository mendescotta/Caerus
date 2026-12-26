use crate::backend::package::{
    Package, PackageExtraInfo, PackageObject, PkgMark, PkgState, RepoCopy,
};
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use gio::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::process::Command;
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

type LoadCb = Box<dyn Fn(&str)>;
type LoadFinishedCb = Box<dyn Fn(u32)>;
type NextLoadCb = RefCell<Option<Box<dyn FnOnce(Result<(), String>)>>>;
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ApkRecord {
    name: String,
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    arch: String,
    #[serde(default)]
    license: String,
    #[serde(default)]
    maintainer: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    file_size: u64,
    #[serde(default)]
    installed_size: u64,
    #[serde(default)]
    repositories: Vec<String>,
}
enum ResultMsg {
    Packages(Result<Vec<Package>, String>),
}
enum Cmd {
    Reload,
    Deps(String, mpsc::Sender<Option<Vec<String>>>),
    Rdeps(String, mpsc::Sender<Option<Vec<String>>>),
    Files(String, mpsc::Sender<Option<Vec<String>>>),
    Extra(String, mpsc::Sender<Option<PackageExtraInfo>>),
    Missing(mpsc::Sender<Option<Vec<String>>>),
    RdepsMany(Vec<String>, mpsc::Sender<Option<Vec<(String, String)>>>),
    Preview(
        Vec<PreviewOp>,
        mpsc::Sender<Result<TransactionPreview, TransactionError>>,
    ),
    Stop,
}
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
    pub fn get_missing_deps_async(&self, n: &str, f: impl FnOnce(Option<Vec<String>>) + 'static) {
        let _ = n;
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

/// Orders two APK versions the way apk-tools does: numeric components, an
/// optional letter, `_suffix[N]` (`alpha`/`beta`/`pre`/`rc` sort before the
/// release, `cvs`/`svn`/`git`/`hg`/`p` after) and `-rN`. A version apk-tools
/// would reject falls back to plain string order. Non-initial numeric components
/// use lexical order when either starts with zero, matching apk-tools.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (Some(ta), Some(tb)) = (version_tokens(a), version_tokens(b)) else {
        return a.cmp(b);
    };
    let mut ia = ta.iter();
    let mut ib = tb.iter();
    loop {
        let (x, y) = (ia.next(), ib.next());
        match (x, y) {
            (None, None) => return Ordering::Equal,
            (Some(&(kx, vx, raw_x)), Some(&(ky, vy, raw_y))) if kx == ky => {
                let order = if kx == VersionToken::Digit
                    && (raw_x.starts_with('0') || raw_y.starts_with('0'))
                {
                    raw_x.cmp(raw_y)
                } else {
                    vx.cmp(&vy)
                };
                match order {
                    Ordering::Equal => continue,
                    order => return order,
                }
            }
            _ => {
                // A pre-release suffix sorts before whatever the other side has;
                // otherwise the side that ran out, or moved to a later kind of
                // token, is the older one.
                let kx = x.map_or(VersionToken::End, |t| t.0);
                let ky = y.map_or(VersionToken::End, |t| t.0);
                if kx == VersionToken::Suffix && x.is_some_and(|t| t.1 < 0) {
                    return Ordering::Less;
                }
                if ky == VersionToken::Suffix && y.is_some_and(|t| t.1 < 0) {
                    return Ordering::Greater;
                }
                return ky.cmp(&kx);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum VersionToken {
    InitialDigit,
    Digit,
    Letter,
    Suffix,
    SuffixNo,
    Revision,
    End,
}

fn version_tokens(v: &str) -> Option<Vec<(VersionToken, i64, &str)>> {
    fn number<'a>(s: &'a [u8], i: &mut usize) -> Option<(i64, &'a str)> {
        let start = *i;
        while *i < s.len() && s[*i].is_ascii_digit() {
            *i += 1;
        }
        let raw = std::str::from_utf8(&s[start..*i]).ok()?;
        Some((raw.parse().ok()?, raw))
    }
    let s = v.as_bytes();
    let mut i = 0;
    let (initial, raw) = number(s, &mut i)?;
    let mut out = vec![(VersionToken::InitialDigit, initial, raw)];
    while i < s.len() {
        match s[i] {
            b'.' if matches!(
                out.last(),
                Some((VersionToken::InitialDigit | VersionToken::Digit, _, _))
            ) =>
            {
                i += 1;
                let (value, raw) = number(s, &mut i)?;
                out.push((VersionToken::Digit, value, raw));
            }
            c @ b'a'..=b'z'
                if matches!(
                    out.last(),
                    Some((VersionToken::InitialDigit | VersionToken::Digit, _, _))
                ) =>
            {
                i += 1;
                out.push((VersionToken::Letter, i64::from(c), ""));
            }
            b'_' => {
                i += 1;
                let start = i;
                while i < s.len() && s[i].is_ascii_lowercase() {
                    i += 1;
                }
                let rank = match &s[start..i] {
                    b"alpha" => -4,
                    b"beta" => -3,
                    b"pre" => -2,
                    b"rc" => -1,
                    b"cvs" => 1,
                    b"svn" => 2,
                    b"git" => 3,
                    b"hg" => 4,
                    b"p" => 5,
                    _ => return None,
                };
                out.push((VersionToken::Suffix, rank, ""));
                if i < s.len() && s[i].is_ascii_digit() {
                    let (value, raw) = number(s, &mut i)?;
                    out.push((VersionToken::SuffixNo, value, raw));
                }
            }
            b'-' if s.get(i + 1) == Some(&b'r') => {
                i += 2;
                let (value, raw) = number(s, &mut i)?;
                out.push((VersionToken::Revision, value, raw));
                if i != s.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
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
fn run(args: &[&str]) -> Result<String, String> {
    let o = Command::new("apk")
        .args(args)
        .output()
        .map_err(|e| format!("could not run apk: {e}"))?;
    if !o.status.success() {
        return Err(String::from_utf8_lossy(&o.stderr).trim().into());
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}
fn worker(rx: mpsc::Receiver<Cmd>, out: mpsc::Sender<ResultMsg>) {
    while let Ok(c) = rx.recv() {
        match c {
            Cmd::Reload => {
                let _ = out.send(ResultMsg::Packages(load()));
            }
            Cmd::Deps(n, t) => {
                let _ = t.send(info(&n, "--depends"));
            }
            Cmd::Rdeps(n, t) => {
                let _ = t.send(
                    installed_reverse_dependencies()
                        .map(|mut graph| graph.remove(&n).unwrap_or_default()),
                );
            }
            Cmd::Files(n, t) => {
                let _ = t.send(info(&n, "--contents"));
            }
            Cmd::Extra(n, t) => {
                let _ = t.send(extra(&n));
            }
            Cmd::Missing(t) => {
                // APK's solver handles dependency closure and reports it in
                // the transaction preview; the XBPS-specific checklist does
                // not apply here.
                let _ = t.send(None);
            }
            Cmd::RdepsMany(ns, t) => {
                let _ = t.send(
                    installed_reverse_dependencies().map(|graph| transitive_rdeps(&graph, &ns)),
                );
            }
            Cmd::Preview(ops, t) => {
                let _ = t.send(preview(&ops));
            }
            Cmd::Stop => break,
        }
    }
}
fn load() -> Result<Vec<Package>, String> {
    load_with(run)
}

fn load_with(
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
) -> Result<Vec<Package>, String> {
    const FIELDS: &str = "name,version,description,arch,license,maintainer,url,file-size,installed-size,repositories";
    let all = query(&[
        "query",
        "--from",
        "repositories",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let ins = query(&[
        "query",
        "--installed",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let up = query(&[
        "query",
        "--upgradable",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let installed = records(&ins)?
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect::<HashMap<_, _>>();
    let ups = records(&up)?
        .into_iter()
        .map(|p| p.name)
        .collect::<HashSet<_>>();
    let mut map = HashMap::new();
    for available in records(&all)? {
        let old = installed.get(&available.name);
        map.insert(
            available.name.clone(),
            Package {
                name: available.name,
                version_installed: old.map(|p| p.version.clone()),
                version_available: Some(available.version),
                short_desc: available.description,
                long_desc: None,
                tags: available.license,
                maintainer: available.maintainer,
                install_size: available.installed_size,
                download_size: available.file_size,
                repository: repository_url(&available.repositories),
                state: if old.is_some() {
                    if ups.contains(old.map(|p| p.name.as_str()).unwrap_or_default()) {
                        PkgState::Upgradable
                    } else {
                        PkgState::Installed
                    }
                } else {
                    PkgState::NotInstalled
                },
                mark: PkgMark::None,
                essential: false,
                arch: Some(available.arch),
                is_orphan: false,
                is_repolocked: false,
                candidate_stale: false,
            },
        );
    }
    for (n, p) in installed {
        map.entry(n.clone()).or_insert(Package {
            name: n,
            version_installed: Some(p.version),
            version_available: None,
            short_desc: p.description,
            tags: p.license,
            maintainer: p.maintainer,
            download_size: p.file_size,
            repository: repository_url(&p.repositories),
            install_size: p.installed_size,
            state: PkgState::Installed,
            arch: Some(p.arch),
            ..Package::default()
        });
    }
    let mut v = map.into_values().collect::<Vec<_>>();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}
fn records(s: &str) -> Result<Vec<ApkRecord>, String> {
    serde_json::from_str(s).map_err(|error| format!("could not parse APK query JSON: {error}"))
}
fn repository_url(repositories: &[String]) -> Option<String> {
    repositories
        .iter()
        .find(|repo| repo.as_str() != "lib/apk/db/installed")
        .cloned()
}
/// Repository copies of one `apk query` record. apk reports, per
/// name+version record, every repository index that carries exactly that
/// version; `extra` passes `--all-matches` so every version yields a record
/// (without it apk returns only the best match). Assumes apk-tools v3 query
/// semantics (not verifiable on the dev machine, which has no apk). apk does not
/// record which repository an installed package came from (only the
/// `lib/apk/db/installed` marker), so `installed_from` stays unset.
fn repo_copies(version: &str, repositories: &[String]) -> Vec<RepoCopy> {
    repositories
        .iter()
        .filter(|repo| repo.as_str() != "lib/apk/db/installed")
        .map(|repo| RepoCopy {
            repository: repo.clone(),
            version: version.to_string(),
        })
        .collect()
}
/// Copies across every record `apk query --all-matches` returned for `name`
/// (one record per distinct version), in the order apk reported them.
fn repo_copies_all(name: &str, rows: &[ApkRecord]) -> Vec<RepoCopy> {
    rows.iter()
        .filter(|r| r.name == name)
        .flat_map(|r| repo_copies(&r.version, &r.repositories))
        .collect()
}
fn safe(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('-')
        && n != "."
        && n != ".."
        && !n.ends_with(".apk")
        && n.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+_.-".contains(&c))
}
fn info(n: &str, flag: &str) -> Option<Vec<String>> {
    if !safe(n) {
        return None;
    }
    if flag == "--depends" {
        return dependencies(n, run);
    }
    let out = run(&["info", flag, n]).ok()?;
    Some(
        out.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.ends_with(':'))
            .map(str::to_owned)
            .collect(),
    )
}
fn dependencies(
    name: &str,
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
) -> Option<Vec<String>> {
    let installed = query(&[
        "query",
        "--installed",
        "--fields",
        "depends",
        "--format",
        "json",
        name,
    ])
    .ok()
    .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
    // A successful query with no matches is an empty array, not a command error.
    // A matched package with no depends field genuinely has no dependencies.
    let value =
        match installed.filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty())) {
            Some(value) => value,
            None => serde_json::from_str(
                &query(&["query", "--fields", "depends", "--format", "json", name]).ok()?,
            )
            .ok()?,
        };
    Some(
        value
            .as_array()?
            .iter()
            .filter_map(|record| record.get("depends")?.as_array())
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

fn installed_reverse_dependencies() -> Option<HashMap<String, Vec<String>>> {
    let json = run(&[
        "query",
        "--installed",
        "--fields",
        "name,depends,provides",
        "--format",
        "json",
        "*",
    ])
    .ok()?;
    reverse_dependencies(&json)
}

/// Maps each installed package to the installed packages that need it, by name
/// (`apk info --rdepends` prints versioned names). A dependency counts only when
/// exactly one installed package satisfies it, by name or a `provides` entry:
/// removing one of several providers breaks nothing. File-path dependencies
/// (`/bin/sh`) and conflicts (`!foo`) have no package to point at and are skipped.
fn reverse_dependencies(json: &str) -> Option<HashMap<String, Vec<String>>> {
    #[derive(serde::Deserialize)]
    struct Installed {
        name: String,
        #[serde(default)]
        depends: Vec<String>,
        #[serde(default)]
        provides: Vec<String>,
    }
    fn constraint_name(constraint: &str) -> &str {
        constraint
            .split(['<', '>', '=', '~'])
            .next()
            .unwrap_or(constraint)
    }
    let rows: Vec<Installed> = serde_json::from_str(json).ok()?;
    let mut providers: HashMap<&str, HashSet<&str>> = HashMap::new();
    for row in &rows {
        providers.entry(&row.name).or_default().insert(&row.name);
        for provided in &row.provides {
            providers
                .entry(constraint_name(provided))
                .or_default()
                .insert(&row.name);
        }
    }
    let mut graph: HashMap<String, Vec<String>> = HashMap::new();
    for row in &rows {
        for dep in &row.depends {
            if dep.starts_with(['!', '/']) {
                continue;
            }
            let Some(candidates) = providers.get(constraint_name(dep)) else {
                continue;
            };
            let mut candidates = candidates.iter();
            if let (Some(&provider), None) = (candidates.next(), candidates.next()) {
                if provider != row.name {
                    graph
                        .entry(provider.to_owned())
                        .or_default()
                        .push(row.name.clone());
                }
            }
        }
    }
    for dependents in graph.values_mut() {
        dependents.sort_unstable();
        dependents.dedup();
    }
    Some(graph)
}

/// Every installed package that directly or indirectly needs one of `roots`,
/// paired with the package that pulled it in. Roots are never reported.
fn transitive_rdeps(
    graph: &HashMap<String, Vec<String>>,
    roots: &[String],
) -> Vec<(String, String)> {
    let mut visited: HashSet<&str> = roots.iter().map(String::as_str).collect();
    let mut frontier: Vec<&str> = roots.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    while let Some(current) = frontier.pop() {
        for dependent in graph.get(current).into_iter().flatten() {
            if visited.insert(dependent) {
                out.push((dependent.clone(), current.to_owned()));
                frontier.push(dependent);
            }
        }
    }
    out
}

#[cfg(test)]
mod dependency_tests {
    use super::*;

    const INSTALLED: &str = r#"[
        {"name":"musl","provides":["so:libc.musl-x86_64.so.1=1"]},
        {"name":"oniguruma","depends":["so:libc.musl-x86_64.so.1"],"provides":["so:libonig.so.5=5.4.0"]},
        {"name":"jq","depends":["so:libc.musl-x86_64.so.1","so:libonig.so.5"]},
        {"name":"jq-plugin","depends":["jq>=1.7","/bin/sh","!jq-legacy"]},
        {"name":"busybox","depends":["so:libc.musl-x86_64.so.1"],"provides":["cmd:sh=1.37"]},
        {"name":"dash","provides":["cmd:sh=0.5"]},
        {"name":"script","depends":["cmd:sh"]}
    ]"#;

    #[test]
    fn reverse_dependencies_use_names_and_sole_providers() {
        let graph = reverse_dependencies(INSTALLED).unwrap();
        assert_eq!(graph["oniguruma"], vec!["jq"]);
        assert_eq!(graph["jq"], vec!["jq-plugin"]);
        assert_eq!(graph["musl"], vec!["busybox", "jq", "oniguruma"]);
        // Two installed packages provide cmd:sh, so removing either breaks nothing.
        assert!(!graph.contains_key("busybox") && !graph.contains_key("dash"));
        assert!(reverse_dependencies("not json").is_none());
    }

    #[test]
    fn transitive_reverse_dependencies_follow_the_whole_chain() {
        let graph = reverse_dependencies(INSTALLED).unwrap();
        let mut walk = transitive_rdeps(&graph, &["oniguruma".to_owned()]);
        walk.sort();
        assert_eq!(
            walk,
            vec![
                ("jq".to_owned(), "oniguruma".to_owned()),
                ("jq-plugin".to_owned(), "jq".to_owned())
            ]
        );
        // A root is never reported as its own dependent.
        let walk = transitive_rdeps(&graph, &["oniguruma".to_owned(), "jq".to_owned()]);
        assert_eq!(walk, vec![("jq-plugin".to_owned(), "jq".to_owned())]);
    }

    /// Every dependent we report must be one apk itself lists. apk may list more:
    /// dependents through file paths or one of several installed providers.
    #[test]
    #[ignore = "needs an APK system; run with --ignored"]
    fn reverse_dependencies_agree_with_apk_info_on_this_system() {
        let graph = installed_reverse_dependencies().expect("apk query failed");
        let (mut checked, mut apk_only) = (0, 0);
        for (package, dependents) in &graph {
            let listed: HashSet<String> = run(&["info", "--rdepends", package])
                .unwrap()
                .lines()
                .skip(1)
                .filter(|line| !line.trim().is_empty())
                .map(|pkgver| {
                    let mut parts = pkgver.trim().rsplitn(3, '-');
                    parts.nth(2).unwrap_or(pkgver).to_owned()
                })
                .collect();
            for dependent in dependents {
                assert!(
                    listed.contains(dependent),
                    "{dependent} needs {package} by our graph, apk lists {listed:?}"
                );
            }
            checked += dependents.len();
            apk_only += listed.len().saturating_sub(dependents.len());
        }
        assert!(checked > 0, "no reverse dependencies found");
        eprintln!("{checked} dependents confirmed by apk, {apk_only} listed only by apk");
    }

    #[test]
    fn uninstalled_package_uses_repository_dependencies_after_empty_query() {
        let mut calls = 0;
        let result = dependencies("app", |args| {
            calls += 1;
            if args.contains(&"--installed") {
                Ok("[]".into())
            } else {
                Ok(r#"[{"depends":["so:libc.so","libfoo>=2"]}]"#.into())
            }
        });
        assert_eq!(result, Some(vec!["so:libc.so".into(), "libfoo>=2".into()]));
        assert_eq!(calls, 2);
    }

    #[test]
    fn installed_dependency_free_package_does_not_use_repository_metadata() {
        assert_eq!(
            dependencies("app", |args| {
                assert!(args.contains(&"--installed"));
                Ok("[{}]".into())
            }),
            Some(vec![])
        );
    }

    #[test]
    fn failed_installed_query_falls_back_and_failed_repository_query_is_unavailable() {
        assert_eq!(
            dependencies("app", |args| {
                if args.contains(&"--installed") {
                    Err("unavailable".into())
                } else {
                    Ok(r#"[{"depends":["libfoo"]}]"#.into())
                }
            }),
            Some(vec!["libfoo".into()])
        );
        assert_eq!(dependencies("app", |_| Err("unavailable".into())), None);
    }
}

fn extra(n: &str) -> Option<PackageExtraInfo> {
    if !safe(n) {
        return None;
    }
    let mut x = PackageExtraInfo::default();
    let query = run(&[
        "query",
        "--all-matches",
        "--fields",
        "name,version,url,license,file-size,repositories",
        "--format",
        "json",
        n,
    ])
    .ok()?;
    let all = records(&query).ok()?;
    x.repo_copies = repo_copies_all(n, &all);
    // The detail fields describe the newest version when several match.
    let record = all.into_iter().filter(|r| r.name == n).reduce(|best, r| {
        if compare_versions(&r.version, &best.version) == std::cmp::Ordering::Greater {
            r
        } else {
            best
        }
    })?;
    x.homepage = Some(record.url);
    x.license = Some(record.license);
    x.repository = record
        .repositories
        .into_iter()
        .find(|repo| repo != "lib/apk/db/installed");
    x.download_size = record.file_size;
    let installed = run(&[
        "query",
        "--installed",
        "--fields",
        "name,version",
        "--format",
        "json",
        n,
    ])
    .ok()
    .and_then(|json| records(&json).ok())
    .is_some_and(|rows| rows.iter().any(|row| row.name == n));
    x.installed = installed;
    if installed {
        if let Ok(world) = std::fs::read_to_string("/etc/apk/world") {
            x.apk_world_root = Some(world_names(&world).contains(n));
        }
    }
    if let Some(provides) = info(n, "--provides") {
        x.provides = provides;
    }
    if let Some(replaces) = info(n, "--replaces") {
        x.replaces = replaces;
    }
    Some(x)
}

fn preview(ops: &[PreviewOp]) -> Result<TransactionPreview, TransactionError> {
    use crate::backend::transaction_preview::{TransAction, TransactionPreviewItem};
    if ops.is_empty() {
        return Ok(TransactionPreview::default());
    }
    let mut kind = None;
    let mut names = Vec::new();
    let mut full_upgrade = false;
    for op in ops {
        let (verb, name) = match op {
            PreviewOp::Install(name) => ("add", name),
            PreviewOp::Update(name) => ("upgrade", name),
            PreviewOp::Remove(name) => ("del", name),
            PreviewOp::Reinstall(name) => {
                return Err(TransactionError::Other(format!(
                    "Reinstallation is unavailable with the APK backend ({name})"
                )));
            }
            PreviewOp::Purge(name) => {
                return Err(TransactionError::Other(format!(
                    "APK does not provide Void-style recursive purge ({name})"
                )));
            }
            #[cfg(feature = "apk")]
            PreviewOp::FullUpgrade => {
                if ops.len() != 1 {
                    return Err(TransactionError::Other(
                        "A full APK upgrade cannot be combined with other preview operations"
                            .into(),
                    ));
                }
                full_upgrade = true;
                kind = Some("upgrade");
                continue;
            }
        };
        if !safe(name) {
            return Err(TransactionError::Other("Invalid package name".into()));
        }
        if kind.is_some_and(|previous| previous != verb) {
            return Err(TransactionError::Other(
                "APK preview cannot safely combine installation, upgrade, and removal requests; apply one operation type at a time".into(),
            ));
        }
        kind = Some(verb);
        names.push(name.as_str());
    }
    if names.is_empty() && !full_upgrade {
        return Ok(TransactionPreview::default());
    }
    names.sort_unstable();
    names.dedup();
    let verb = kind.ok_or_else(|| TransactionError::Other("empty APK preview".into()))?;
    let mut command = Command::new("apk");
    command
        .env("LC_ALL", "C")
        .args([verb, "--simulate", "--no-progress"]);
    if verb == "upgrade" {
        // The helper never self-upgrades apk mid-transaction; preview the same plan.
        command.arg("--no-self-upgrade");
    }
    if !full_upgrade {
        command.arg("--");
    }
    command.args(&names);
    let output = command
        .output()
        .map_err(|error| TransactionError::Other(format!("could not run apk: {error}")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(TransactionError::Other(text.trim().to_owned()));
    }
    let blocked = blocked_removals(&text);
    if verb == "del" && !blocked.is_empty() {
        return Err(TransactionError::Other(format!(
            "APK would keep these packages because installed packages or world entries still need them:\n{}",
            blocked.join("\n")
        )));
    }
    let plan = parse_simulation(&text).ok_or_else(|| {
        TransactionError::Other(format!(
            "APK simulation returned an unrecognized transaction plan; refusing an incomplete preview. Output: {}",
            text.trim()
        ))
    })?;
    let mut p = TransactionPreview::default();
    let (available, installed) = plan_records(
        run,
        &plan
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|error| {
        TransactionError::Other(format!("could not look up APK package sizes: {error}"))
    })?;
    // Index once: a plan can hold hundreds of packages, each of which would
    // otherwise rescan every record. `names` is sorted and deduplicated.
    let by_version: HashMap<(&str, &str), &_> = available
        .iter()
        .map(|row| ((row.name.as_str(), row.version.as_str()), row))
        .collect();
    for (name, version, action) in plan {
        let record = by_version.get(&(name.as_str(), version.as_str())).copied();
        let previous_record = installed.get(&name);
        let previous_version = previous_record.map(|row| row.version.clone());
        let installed_size = if action == TransAction::Remove {
            previous_record.map_or(0, |row| row.installed_size)
        } else {
            record.map_or(0, |row| row.installed_size)
        };
        let item = TransactionPreviewItem {
            requested: (full_upgrade && action != TransAction::Install)
                || names.binary_search(&name.as_str()).is_ok(),
            previous_version,
            pkgname: name,
            pkgver: version,
            action,
            installed_size,
            download_size: if action == TransAction::Remove {
                0
            } else {
                record.map_or(0, |row| row.file_size)
            },
        };
        match action {
            TransAction::Install => {
                p.install_pkgs += 1;
                p.download_pkgs += 1;
                p.total_download_size = p.total_download_size.saturating_add(item.download_size);
                p.total_installed_size = p.total_installed_size.saturating_add(item.installed_size);
            }
            TransAction::Update | TransAction::Reinstall => {
                p.update_pkgs += 1;
                p.download_pkgs += 1;
                p.total_download_size = p.total_download_size.saturating_add(item.download_size);
                if let (Some(new), Some(old)) = (record, previous_record) {
                    p.total_installed_size = p
                        .total_installed_size
                        .saturating_add(new.installed_size.saturating_sub(old.installed_size));
                    p.total_removed_size = p
                        .total_removed_size
                        .saturating_add(old.installed_size.saturating_sub(new.installed_size));
                }
            }
            TransAction::Remove => {
                p.remove_pkgs += 1;
                p.total_removed_size = p.total_removed_size.saturating_add(item.installed_size);
            }
            _ => {}
        }
        if action == TransAction::Remove || record.is_some() {
            p.disk_size_change += crate::backend::transaction_preview::installed_delta(
                action,
                previous_record.map(|row| row.installed_size),
                item.installed_size,
            );
        }
        p.items.push(item);
    }
    Ok(p)
}

/// Sizes for every package in a preview plan: available versions and the
/// installed ones, each in a single `apk query` (names apk does not know are
/// skipped, not errors), so previewing a full upgrade costs two calls in total.
/// A failed query or unreadable output is an error, not a plan without sizes.
fn plan_records(
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
    names: &[&str],
) -> Result<(Vec<ApkRecord>, HashMap<String, ApkRecord>), String> {
    if names.is_empty() {
        return Ok((Vec::new(), HashMap::new()));
    }
    let mut fetch = |installed: bool, fields: &str| {
        let mut args = vec!["query"];
        if installed {
            args.push("--installed");
        } else {
            args.extend(["--from", "repositories", "--all-matches"]);
        }
        args.extend(["--fields", fields, "--format", "json"]);
        args.extend(names);
        records(&query(&args)?)
    };
    let available = fetch(false, "name,version,file-size,installed-size")?;
    let installed = fetch(true, "name,version,installed-size")?
        .into_iter()
        .map(|row| (row.name.clone(), row))
        .collect();
    Ok((available, installed))
}

fn parse_simulation(
    output: &str,
) -> Option<
    Vec<(
        String,
        String,
        crate::backend::transaction_preview::TransAction,
    )>,
> {
    use crate::backend::transaction_preview::TransAction;
    let mut items = Vec::new();
    let mut expected_total = None;
    for line in output.lines().map(str::trim) {
        if !line.starts_with('(') {
            continue;
        }
        let (counter, rest) = line.split_once(')')?;
        // apk pads the ordinal to the total's width: "( 1/79)".
        let (ordinal, total) = counter.trim_start_matches('(').split_once('/')?;
        let (ordinal, total): (usize, usize) =
            (ordinal.trim().parse().ok()?, total.trim().parse().ok()?);
        // The plan must be numbered 1..=total without gaps or repeats.
        if ordinal != items.len() + 1 || ordinal > total {
            return None;
        }
        // Every row repeats the same announced total.
        if expected_total.is_some_and(|first| first != total) {
            return None;
        }
        expected_total = Some(total);
        let (verb, package) = rest.trim().split_once(' ')?;
        let (name, version) = package.split_once(' ')?;
        // A package pinned to a tagged repository prints as "name@tag".
        let name = match name.split_once('@') {
            Some((name, tag)) if safe(tag) => name,
            Some(_) => return None,
            None => name,
        };
        let action = match verb {
            "Installing" => TransAction::Install,
            "Upgrading" | "Downgrading" => TransAction::Update,
            // "Replacing" swaps in another build of the same version.
            "Reinstalling" | "Replacing" => TransAction::Reinstall,
            "Purging" | "Removing" => TransAction::Remove,
            _ => return None,
        };
        if !safe(name) || !version.starts_with('(') || !version.ends_with(')') {
            return None;
        }
        let version = &version[1..version.len() - 1];
        let version = version.rsplit_once(" -> ").map_or(version, |(_, new)| new);
        items.push((name.to_owned(), version.to_owned(), action));
    }
    if items.is_empty() {
        // A genuine no-op prints only the summary line.
        let no_op = output
            .lines()
            .map(str::trim)
            .any(|l| l.starts_with("OK:") || l == "No changes");
        return no_op.then_some(items);
    }
    // A truncated plan (fewer rows than announced) must not be confirmable.
    (expected_total == Some(items.len())).then_some(items)
}

/// `apk del` exits successfully but only drops the world constraint when other
/// packages or world entries still need a requested one; it lists them as
/// `name: dependents`, wrapping dependents onto further, deeper-indented lines
/// (which may themselves contain a colon, as in `cmd:git`).
fn blocked_removals(output: &str) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row_indent = None;
    for line in output.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if line.contains("are not removed due to:") {
            row_indent = Some(usize::MAX);
        } else if let Some(first) = row_indent.filter(|_| indent > 0 && !trimmed.is_empty()) {
            match rows.last_mut() {
                Some(row) if indent > first => {
                    row.push(' ');
                    row.push_str(trimmed.trim_end());
                }
                _ => {
                    row_indent = Some(indent);
                    rows.push(trimmed.trim_end().to_owned());
                }
            }
        } else {
            row_indent = None;
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    #[test]
    fn reports_removals_apk_keeps_for_dependents() {
        let output = "World updated, but the following packages are not removed due to:\n  musl: build-base rust\n        jq\n  oniguruma: jq\n  git: world\n       cmd:git\n\nOK: 9099 KiB in 18 packages\n";
        assert_eq!(
            super::blocked_removals(output),
            vec![
                "musl: build-base rust jq",
                "oniguruma: jq",
                "git: world cmd:git"
            ]
        );
        assert!(super::blocked_removals(
            "(1/2) Purging jq (1.8.2-r0)\n(2/2) Purging oniguruma (6.9.10-r0)\nOK: 8208 KiB in 16 packages\n"
        )
        .is_empty());
    }

    #[test]
    fn apk_version_order() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        for (a, b, want) in [
            ("1.0", "1.0", Equal),
            ("1.0-r1", "1.0-r0", Greater),
            ("1.10", "1.9", Greater),
            ("1.0", "1.0.1", Less),
            ("1.0a", "1.0", Greater),
            ("1.0a", "1.0.1", Less),
            ("1.0_rc1", "1.0", Less),
            ("1.0_alpha2", "1.0_beta1", Less),
            ("1.0_p1", "1.0", Greater),
            ("1.0_p1", "1.0-r5", Greater),
            ("26.03-r0", "26.02-r3", Greater),
            ("2.0", "1.99_git20260101", Greater),
        ] {
            assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
            assert_eq!(compare_versions(b, a), want.reverse(), "{b} vs {a}");
        }
    }

    use super::*;
    #[test]
    fn leading_zero_components_follow_apk_order_in_package_details() {
        use std::cmp::Ordering::{Equal, Greater, Less};
        for (a, b, want) in [
            ("1.01-r0", "1.1-r0", Less),
            ("1.1-r0", "1.02-r0", Greater),
            ("1.001", "1.01", Less),
            ("1.0", "1.00", Less),
            ("01.1", "1.1", Equal),
            ("1.0-r01", "1.0-r1", Equal),
            ("1.0_rc01", "1.0_rc1", Equal),
        ] {
            assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
            assert_eq!(compare_versions(b, a), want.reverse(), "{b} vs {a}");
        }
        let package = Package {
            name: "app".into(),
            state: PkgState::Upgradable,
            version_installed: Some("1.01-r0".into()),
            version_available: Some("1.1-r0".into()),
            ..Package::default()
        };
        assert!(package.has_newer_available_version());
    }

    #[test]
    fn parses_apk_query_json_fields() {
        let r = records(
            r#"[{"name":"7zip","version":"26.03-r0","description":"File archiver with a high compression ratio","arch":"x86_64","license":"LGPL-2.0-only AND BSD-3-Clause AND custom:unrar","url":"https://7-zip.org","installed-size":2908560,"file-size":1278773,"repositories":["https://repo.chimera-linux.org/current/main"]}]"#,
        )
        .unwrap();
        assert_eq!(r[0].name, "7zip");
        assert_eq!(r[0].installed_size, 2_908_560);
        assert_eq!(
            repository_url(&r[0].repositories).as_deref(),
            Some("https://repo.chimera-linux.org/current/main")
        );
    }
    #[test]
    fn serde_parser_handles_escaped_unicode_and_nested_arrays() {
        let r = records(r#"[{"name":"foo","version":"1-r0","description":"say \"héllo\"","repositories":["lib/apk/db/installed","https://repo.example"],"depends":["so:libc.so"]}]"#).unwrap();
        assert_eq!(r[0].description, "say \"héllo\"");
        assert_eq!(
            repository_url(&r[0].repositories).as_deref(),
            Some("https://repo.example")
        );
    }
    #[test]
    fn repo_copies_skip_the_installed_db_marker() {
        let r = records(r#"[{"name":"foo","version":"2-r0","repositories":["lib/apk/db/installed","https://a.example/main","https://b.example/main"]}]"#).unwrap();
        let copies = repo_copies(&r[0].version, &r[0].repositories);
        assert_eq!(
            copies,
            vec![
                RepoCopy {
                    repository: "https://a.example/main".into(),
                    version: "2-r0".into()
                },
                RepoCopy {
                    repository: "https://b.example/main".into(),
                    version: "2-r0".into()
                }
            ]
        );
        assert!(repo_copies("1", &["lib/apk/db/installed".into()]).is_empty());
    }
    #[test]
    fn repo_copies_all_collects_distinct_versions_across_records() {
        let r = records(r#"[{"name":"foo","version":"1-r0","repositories":["https://a.example/main"]},{"name":"foo","version":"2-r0","repositories":["https://b.example/main"]},{"name":"foobar","version":"9-r0","repositories":["https://c.example"]}]"#).unwrap();
        let copies = repo_copies_all("foo", &r);
        assert_eq!(copies.len(), 2);
        assert_eq!(copies[0].version, "1-r0");
        assert_eq!(copies[1].repository, "https://b.example/main");
        assert_eq!(copies[1].version, "2-r0");
    }
    #[test]
    fn package_name_allowlist_rejects_switches() {
        assert!(!safe("--help"));
        assert!(!safe("/tmp/foo.apk"));
        assert!(!safe("foo.apk"));
        assert!(safe("foo+bar"));
    }

    #[test]
    #[ignore = "needs an APK system with `gimp` not installed; run with --ignored"]
    fn install_preview_reports_sizes_for_every_package_on_this_system() {
        let started = std::time::Instant::now();
        let preview = preview(&[PreviewOp::Install("gimp".into())]).expect("preview failed");
        let installs: Vec<_> = preview
            .items
            .iter()
            .filter(|item| item.action == crate::backend::transaction_preview::TransAction::Install)
            .collect();
        assert!(installs.len() > 10, "expected many new packages");
        for item in &installs {
            assert!(item.download_size > 0, "{} has no size", item.pkgname);
        }
        eprintln!(
            "previewed {} packages in {:?}",
            preview.items.len(),
            started.elapsed()
        );
    }

    #[test]
    fn preview_sizes_take_two_queries_whatever_the_plan_size() {
        let mut calls = Vec::new();
        let (available, installed) = plan_records(
            |args| {
                calls.push(args.join(" "));
                Ok(if args.contains(&"--installed") {
                    r#"[{"name":"app","version":"1-r0","installed-size":10}]"#.into()
                } else {
                    assert!(args.starts_with(&["query", "--from", "repositories", "--all-matches"]));
                    r#"[{"name":"app","version":"3-r0","file-size":9},{"name":"app","version":"2-r0","file-size":5},{"name":"dep","version":"1-r0"}]"#.into()
                })
            },
            &["app", "dep", "gone"],
        )
        .unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|call| call.ends_with("json app dep gone")));
        assert_eq!(available.len(), 3);
        let planned = available
            .iter()
            .find(|row| row.name == "app" && row.version == "2-r0")
            .unwrap();
        assert_eq!(planned.file_size, 5);
        assert_eq!(installed["app"].installed_size, 10);
        assert!(!installed.contains_key("dep"));

        let mut called = false;
        let (available, installed) = plan_records(
            |_| {
                called = true;
                Ok("[]".into())
            },
            &[],
        )
        .unwrap();
        assert!(!called && available.is_empty() && installed.is_empty());

        assert!(plan_records(|_| Err("apk failed".into()), &["app"]).is_err());
        assert!(plan_records(|_| Ok("not json".into()), &["app"]).is_err());
    }

    #[test]
    fn a_changing_announced_total_is_refused() {
        let output = "(1/3) Installing alpha (1-r0)\n(2/2) Installing beta (1-r0)\nOK: 1 MiB in 2 packages\n";
        assert!(parse_simulation(output).is_none());
    }

    #[test]
    fn plans_of_ten_or_more_rows_with_padded_ordinals_are_read() {
        let output: String = (1..=12)
            .map(|i| format!("({i:>2}/12) Installing pkg{i} (1.{i}-r0)\n"))
            .chain(["OK: 312.5 MiB in 225 packages\n".to_string()])
            .collect();
        assert!(output.starts_with("( 1/12) Installing pkg1 (1.1-r0)"));
        let plan = parse_simulation(&output).unwrap();
        assert_eq!(plan.len(), 12);
        assert_eq!((plan[0].0.as_str(), plan[0].1.as_str()), ("pkg1", "1.1-r0"));
        assert_eq!(
            plan[0].2,
            crate::backend::transaction_preview::TransAction::Install
        );
        assert_eq!(plan[11].0, "pkg12");
        // Padding does not let a row skip or repeat its place in the plan.
        let skipped = output.replace("( 2/12)", "( 3/12)");
        assert!(parse_simulation(&skipped).is_none());
    }

    /// A plan of `total` installs in apk-tools v3's layout, where the ordinal
    /// is padded to the total's width, or v2's, where it is not.
    fn numbered_plan(total: usize, padded: bool) -> String {
        let width = if padded { total.to_string().len() } else { 0 };
        (1..=total)
            .map(|i| format!("({i:>width$}/{total}) Installing pkg{i} (1.{i}-r0)\n"))
            .chain(["OK: 312.5 MiB in 225 packages\n".to_string()])
            .collect()
    }

    #[test]
    fn plans_of_every_size_are_read_padded_or_not() {
        for total in [1, 9, 10, 99, 100, 120, 1000] {
            for padded in [true, false] {
                let output = numbered_plan(total, padded);
                let plan = parse_simulation(&output)
                    .unwrap_or_else(|| panic!("{total} rows, padded: {padded}"));
                assert_eq!(plan.len(), total);
                assert_eq!(plan[total - 1].0, format!("pkg{total}"));
            }
        }
        assert!(numbered_plan(120, true).starts_with("(  1/120) Installing pkg1"));
        assert!(numbered_plan(120, true).contains("( 99/120) Installing pkg99"));
        // A plan cut short after its padded rows is still refused.
        let output = numbered_plan(120, true);
        let truncated: String = output.lines().take(100).map(|l| format!("{l}\n")).collect();
        assert!(parse_simulation(&truncated).is_none());
    }

    #[test]
    fn replacements_downgrades_and_tagged_packages_are_read() {
        use crate::backend::transaction_preview::TransAction;
        let output = "( 1/10) Installing dep (1.0-r0)\n\
            ( 2/10) Upgrading app (2.0-r0 -> 3.0-r0)\n\
            ( 3/10) Downgrading lib (2.0-r0 -> 1.9-r0)\n\
            ( 4/10) Replacing musl (1.2.5-r0 -> 1.2.5-r0)\n\
            ( 5/10) Reinstalling busybox (1.37.0-r0)\n\
            ( 6/10) Purging old (1.0-r0)\n\
            ( 7/10) Upgrading edge-tool@testing (0.1-r0 -> 0.2-r0)\n\
            ( 8/10) Installing new-tool@community (4.0-r1)\n\
            ( 9/10) Installing py3-foo (1.0-r0)\n\
            (10/10) Installing g++ (14.2.0-r4)\n\
            OK: 312.5 MiB in 225 packages\n";
        let plan = parse_simulation(output).unwrap();
        let rows: Vec<_> = plan
            .iter()
            .map(|(name, version, action)| (name.as_str(), version.as_str(), *action))
            .collect();
        assert_eq!(
            rows,
            [
                ("dep", "1.0-r0", TransAction::Install),
                ("app", "3.0-r0", TransAction::Update),
                ("lib", "1.9-r0", TransAction::Update),
                ("musl", "1.2.5-r0", TransAction::Reinstall),
                ("busybox", "1.37.0-r0", TransAction::Reinstall),
                ("old", "1.0-r0", TransAction::Remove),
                ("edge-tool", "0.2-r0", TransAction::Update),
                ("new-tool", "4.0-r1", TransAction::Install),
                ("py3-foo", "1.0-r0", TransAction::Install),
                ("g++", "14.2.0-r4", TransAction::Install),
            ]
        );
        // Rows the parser cannot price leave the whole plan unconfirmable.
        for row in [
            "(1/1) Updating pinning app@testing (1.0-r0)\n",
            "(1/1) [APK unavailable, skipped] Reinstalling app (1.0-r0)\n",
            "(1/1) Installing app@ (1.0-r0)\n",
            "(1/1) Installing app@a/b (1.0-r0)\n",
        ] {
            assert!(parse_simulation(row).is_none(), "{row}");
        }
    }

    #[test]
    fn parses_all_solver_actions_in_apk_output() {
        let output = "(1/3) Installing dep (1.0-r0)\n(2/3) Upgrading app (2.0-r0 -> 3.0-r0)\n(3/3) Purging old (1.0-r0)\n";
        let plan = parse_simulation(output).unwrap();
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, "dep");
        assert_eq!(
            plan[1].2,
            crate::backend::transaction_preview::TransAction::Update
        );
        assert_eq!(plan[1].1, "3.0-r0");
        assert_eq!(plan[2].0, "old");
        assert_eq!(
            plan[2].2,
            crate::backend::transaction_preview::TransAction::Remove
        );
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
#[cfg(test)]
mod world_tests {
    use super::*;
    #[test]
    fn handles_tagged_versioned_and_commented_world_constraints() {
        assert_eq!(
            world_names("# comment\nfoo@testing>=1.2\nbar~2\nbaz=3\n"),
            HashSet::from(["foo".into(), "bar".into(), "baz".into()])
        );
    }
}

#[cfg(test)]
mod availability_tests {
    use super::*;

    #[test]
    fn repository_versions_and_installed_only_packages_remain_distinct() {
        let packages = load_with(|args| {
            if args.contains(&"--from") {
                assert!(args.windows(2).any(|pair| pair == ["--from", "repositories"]));
                Ok(r#"[{"name":"app","version":"2-r0","repositories":["https://repo.example"]}]"#.into())
            } else if args.contains(&"--installed") {
                Ok(r#"[{"name":"app","version":"1-r0"},{"name":"firefox","version":"3-r0","repositories":["lib/apk/db/installed"]}]"#.into())
            } else {
                assert!(args.contains(&"--upgradable"));
                Ok(r#"[{"name":"app","version":"2-r0"}]"#.into())
            }
        }).unwrap();
        let app = packages.iter().find(|p| p.name == "app").unwrap();
        assert_eq!(app.version_installed.as_deref(), Some("1-r0"));
        assert_eq!(app.version_available.as_deref(), Some("2-r0"));
        assert_eq!(app.state, PkgState::Upgradable);
        let local = packages.iter().find(|p| p.name == "firefox").unwrap();
        assert_eq!(local.version_installed.as_deref(), Some("3-r0"));
        assert_eq!(local.version_available, None);
        assert_eq!(local.repository, None);
        assert_eq!(local.state, PkgState::Installed);
        assert!(crate::ui::catalog::available_apps(&packages)
            .iter()
            .all(|(_, p)| p.name != "firefox"));
    }
}

#[test]
fn review_incomplete_numbered_simulation_is_refused() {
    let output = "(1/2) Installing alpha (1.0-r0)\nOK: 12 MiB in 2 packages\n";
    assert!(parse_simulation(output).is_none());
}
