//! Every call into libxbps, and so every `unsafe` block in Caerus: the rest
//! of the crate is `#![deny(unsafe_code)]` and reaches XBPS only through
//! the safe functions here, all run on `PackageStore`'s worker thread.
//!
//! Invariants the `unsafe` blocks below rely on:
//! - A `xbps_handle` is used by one thread at a time: the worker owns its
//!   handle, and `preview_transaction` makes and ends its own.
//! - Handles start from `new_xbps_handle` (zeroed, `lock_fd = -1` when present), are
//!   initialized with `xbps_init`, and ended with `xbps_end` exactly once.
//! - Objects from `xbps_pkgdb_get_pkg`, `xbps_rpool_get_pkg`,
//!   `xbps_pkgdb_get_pkg_revdeps` and `xbps_dictionary_get*` are borrowed
//!   from the handle's caches and never released here. Objects libxbps
//!   creates for the caller (`xbps_dictionary_all_keys`,
//!   `xbps_find_pkg_orphans`, `xbps_pkgdb_get_pkg_files`) are released once
//!   read. Ownership was confirmed against libxbps 0.60.7: two calls for
//!   the same package return the same object only for the borrowed ones.
//! - Strings handed back by `*_nocopy` getters are copied into Rust
//!   `String`s before the object they belong to can be released.
//! - proplib getters type-check their object and return NULL/false for a
//!   NULL or mistyped one, so casting `xbps_object_t` to a dictionary or
//!   array type before a getter is sound even if the plist is malformed.
//! - Callbacks get their state through `arg` as a `*mut` to a `HashMap`
//!   that outlives the foreach call; no other reference to that map is
//!   used during the call. Only single-threaded foreach variants are used
//!   (`xbps_pkgdb_foreach_cb_multi` runs the callback on one thread per
//!   core, which would race on that map).

use crate::backend::package::{Package, PackageExtraInfo, PkgMark, PkgState, RepoCopy};
use crate::backend::package_store::{Cmd, LoadResult};
use crate::backend::transaction_preview::{
    PreviewOp, TransAction, TransactionError, TransactionPreview, TransactionPreviewItem,
};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::mpsc;
use xbps_sys::read_only_handle as new_xbps_handle;

pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let ca = cstr(a);
    let cb = cstr(b);
    // SAFETY: both pointers are NUL-terminated strings that outlive the
    // call; xbps_cmpver only reads them.
    unsafe { xbps_sys::xbps_cmpver(ca.as_ptr(), cb.as_ptr()) }.cmp(&0)
}

pub(super) fn worker_main(cmd_rx: mpsc::Receiver<Cmd>, result_tx: mpsc::Sender<LoadResult>) {
    let mut xh = new_xbps_handle();
    let mut inited = false;
    let mut last = LastInventory::default();

    while let Ok(cmd) = cmd_rx.recv() {
        match cmd {
            Cmd::Reload => {
                crate::startup::trace("XBPS cached metadata load started");
                let result = do_reload(&mut xh, &mut inited, &mut last);
                crate::startup::trace("XBPS cached metadata load completed");
                let _ = result_tx.send(result);
            }
            Cmd::GetDeps(name, reply) => {
                let _ = reply.send(get_deps(&mut xh, inited, &name));
            }
            Cmd::GetRdeps(name, reply) => {
                let _ = reply.send(get_rdeps(&mut xh, inited, &name));
            }
            Cmd::GetFiles(name, reply) => {
                let _ = reply.send(get_files(&mut xh, inited, &name));
            }
            Cmd::GetExtraInfo(name, reply) => {
                let _ = reply.send(get_extra_info(&mut xh, inited, &name, &last));
            }
            Cmd::GetMissingDeps(name, snapshot, reply) => {
                let _ = reply.send(get_missing_deps(&mut xh, inited, &name, &snapshot));
            }
            Cmd::GetRdepsTransitiveMany(names, reply) => {
                let _ = reply.send(get_rdeps_transitive_many(&mut xh, inited, &names));
            }
            Cmd::PreviewTransaction(ops, reply) => {
                let _ = reply.send(preview_transaction(&ops));
            }
            Cmd::Shutdown => break,
        }
    }

    if inited {
        // SAFETY: `xh` was initialized by do_reload and is ended once here.
        // `xbps_end` only releases pkgdb; the repository pool is released
        // first, as every other teardown here does, so no queued pool
        // entry outlives the handle it points at.
        unsafe {
            xbps_sys::xbps_rpool_release(&mut xh);
            xbps_sys::xbps_end(&mut xh);
        }
    }
}

fn cstr(s: &str) -> CString {
    CString::new(s).unwrap_or_default()
}

/// The non-empty string `d[key]`, copied.
///
/// # Safety
/// `d` is NULL or a live proplib object (see the module invariants).
unsafe fn dict_str(d: xbps_sys::xbps_dictionary_t, key: &str) -> Option<String> {
    if d.is_null() {
        return None;
    }
    let ckey = cstr(key);
    let mut val: *const c_char = std::ptr::null();
    let _ = xbps_sys::xbps_dictionary_get_cstring_nocopy(d, ckey.as_ptr(), &mut val);
    if val.is_null() {
        return None;
    }
    let s = CStr::from_ptr(val).to_string_lossy().into_owned();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// `d[key]` as a string, or its string-array elements joined with ", ".
///
/// # Safety
/// As `dict_str`.
unsafe fn dict_str_or_array_joined(d: xbps_sys::xbps_dictionary_t, key: &str) -> Option<String> {
    if d.is_null() {
        return None;
    }
    if let Some(s) = dict_str(d, key) {
        return Some(s);
    }
    let ckey = cstr(key);
    let arr = xbps_sys::xbps_dictionary_get(d, ckey.as_ptr()) as xbps_sys::xbps_array_t;
    if arr.is_null() {
        return None;
    }
    let n = xbps_sys::xbps_array_count(arr);
    if n == 0 {
        return None;
    }
    let mut parts = Vec::new();
    for i in 0..n {
        let mut item: *const c_char = std::ptr::null();
        let _ = xbps_sys::xbps_array_get_cstring_nocopy(arr, i, &mut item);
        if item.is_null() {
            continue;
        }
        parts.push(CStr::from_ptr(item).to_string_lossy().into_owned());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

fn extract_version<'a>(pkgver: &'a str, pkgname: &str) -> &'a str {
    if let Some(rest) = pkgver.strip_prefix(pkgname) {
        if let Some(ver) = rest.strip_prefix('-') {
            return ver;
        }
    }
    pkgver
}

/// Every repository copy per package name, in configured repository order.
/// Only names offered by more than one repository have an entry; a single
/// copy is already described by the candidate itself (see `copies_for`).
type RepoCopies = HashMap<String, Vec<RepoCopy>>;

/// The previous load's candidates (for the stale fallback) and copies (for
/// the detail pane).
#[derive(Default)]
struct LastInventory {
    candidates: HashMap<String, Package>,
    copies: RepoCopies,
}

#[derive(Default)]
struct RepoInventory {
    candidates: HashMap<String, Package>,
    copies: RepoCopies,
    loaded: HashSet<String>,
    /// libxbps `bestmatching=true`: the highest version across repositories
    /// is the candidate instead of the first repository's copy.
    best_match: bool,
}

/// Records one repository's copy of `name` and says whether it becomes the
/// displayed candidate. `existing` is the current candidate, if any. Like
/// libxbps, the first repository in configured order wins, unless
/// `best_match` is set, in which case a strictly higher version replaces it
/// (ties keep the earlier repository).
fn note_repo_copy(
    copies: &mut RepoCopies,
    existing: Option<&Package>,
    name: &str,
    copy: RepoCopy,
    best_match: bool,
) -> bool {
    let Some(current) = existing else {
        return true;
    };
    let wins = best_match
        && current
            .version_available
            .as_deref()
            .is_none_or(|cur| compare_versions(&copy.version, cur) == std::cmp::Ordering::Greater);
    let list = copies.entry(name.to_string()).or_insert_with(|| {
        vec![RepoCopy {
            repository: current.repository.clone().unwrap_or_default(),
            version: current.version_available.clone().unwrap_or_default(),
        }]
    });
    list.push(copy);
    wins
}

/// All repository copies of `name`: the recorded list, or the lone candidate.
fn copies_for(
    name: &str,
    candidates: &HashMap<String, Package>,
    copies: &RepoCopies,
) -> Vec<RepoCopy> {
    if let Some(list) = copies.get(name) {
        return list.clone();
    }
    candidates
        .get(name)
        .filter(|p| !p.candidate_stale)
        .and_then(|p| {
            Some(RepoCopy {
                repository: p.repository.clone()?,
                version: p.version_available.clone()?,
            })
        })
        .into_iter()
        .collect()
}

/// Re-adds cached candidates whose configured origin failed to load and
/// that no healthy repository offers any more. Their cached copies are not
/// restored: they are unverified, so the detail list omits them
/// (`copies_for` also skips a stale lone candidate).
fn restore_stale_candidates(
    candidates: &mut HashMap<String, Package>,
    last: &LastInventory,
    failed: &HashSet<&String>,
) {
    for (name, old) in &last.candidates {
        if old
            .repository
            .as_ref()
            .is_some_and(|uri| failed.contains(uri))
            && !candidates.contains_key(name)
        {
            let mut stale = old.clone();
            stale.candidate_stale = true;
            candidates.insert(name.clone(), stale);
        }
    }
}

/// libxbps only considers the repository a repolocked package was installed
/// from, so its candidate and upgrade state come from that repository's copy
/// even when `bestmatching` would pick a newer copy elsewhere. Held, broken
/// and stale-candidate packages are left alone. A package whose locked
/// repository offers no copy has no candidate: xbps will not install
/// another repository's copy over it.
fn apply_repolock(p: &mut Package, copies: &[RepoCopy]) {
    if !p.is_repolocked || p.candidate_stale {
        return;
    }
    let Some(locked) = p.repository.as_deref() else {
        return;
    };
    let Some(copy) = copies.iter().find(|c| c.repository == locked) else {
        p.version_available = None;
        if p.state == PkgState::Upgradable {
            p.state = PkgState::Installed;
        }
        return;
    };
    p.version_available = Some(copy.version.clone());
    if !matches!(p.state, PkgState::Installed | PkgState::Upgradable) {
        return;
    }
    p.state = match &p.version_installed {
        Some(inst) if compare_versions(inst, &copy.version) == std::cmp::Ordering::Less => {
            PkgState::Upgradable
        }
        _ => PkgState::Installed,
    };
}

/// `xbps_rpool_foreach` callback: adds every package each repository
/// index offers that isn't in the map yet.
///
/// # Safety
/// Only called by libxbps with a live `repo` (or NULL) and `arg` pointing
/// at the `RepoInventory` `load_inventory` passed, with no other
/// reference to it in use for the duration.
unsafe extern "C" fn rpool_repo_cb(
    repo: *mut xbps_sys::xbps_repo,
    arg: *mut c_void,
    _done: *mut bool,
) -> c_int {
    if repo.is_null() {
        return 0;
    }
    let inventory = &mut *arg.cast::<RepoInventory>();
    let idx = (*repo).idx;
    if idx.is_null() {
        return 0;
    }
    let repo_uri = if (*repo).uri.is_null() {
        None
    } else {
        Some(CStr::from_ptr((*repo).uri).to_string_lossy().into_owned())
    };

    let keys = xbps_sys::xbps_dictionary_all_keys(idx);
    if keys.is_null() {
        return 0;
    }
    if let Some(uri) = &repo_uri {
        inventory.loaded.insert(uri.clone());
    }
    let n = xbps_sys::xbps_array_count(keys);

    for i in 0..n {
        let keyobj = xbps_sys::xbps_array_get(keys, i);
        if keyobj.is_null() {
            continue;
        }
        let pkgname_ptr = xbps_sys::xbps_dictionary_keysym_cstring_nocopy(
            keyobj as xbps_sys::xbps_dictionary_keysym_t,
        );
        if pkgname_ptr.is_null() {
            continue;
        }
        let pkgname = CStr::from_ptr(pkgname_ptr).to_string_lossy().into_owned();
        if pkgname.is_empty() {
            continue;
        }

        let pkgd = xbps_sys::xbps_dictionary_get(idx, pkgname_ptr) as xbps_sys::xbps_dictionary_t;
        if pkgd.is_null() {
            continue;
        }

        let pkgver = dict_str(pkgd, "pkgver");
        let short_desc = dict_str(pkgd, "short_desc").unwrap_or_default();
        let maintainer = dict_str(pkgd, "maintainer").unwrap_or_default();
        let tags = dict_str_or_array_joined(pkgd, "tags").unwrap_or_default();
        let arch = dict_str(pkgd, "architecture");

        let ver = pkgver
            .as_deref()
            .map(|pv| extract_version(pv, &pkgname).to_string());

        let mut isize_: u64 = 0;
        xbps_sys::xbps_dictionary_get_uint64(pkgd, cstr("installed_size").as_ptr(), &mut isize_);
        let mut dsize: u64 = 0;
        xbps_sys::xbps_dictionary_get_uint64(pkgd, cstr("filename-size").as_ptr(), &mut dsize);

        let version_available = ver.or_else(|| pkgver.clone()).unwrap_or_default();

        let copy = RepoCopy {
            repository: repo_uri.clone().unwrap_or_default(),
            version: version_available.clone(),
        };
        if !note_repo_copy(
            &mut inventory.copies,
            inventory.candidates.get(&pkgname),
            &pkgname,
            copy,
            inventory.best_match,
        ) {
            continue;
        }

        inventory.candidates.insert(
            pkgname.clone(),
            Package {
                name: pkgname,
                version_installed: None,
                version_available: Some(version_available),
                short_desc,
                long_desc: None,
                tags,
                maintainer,
                install_size: isize_,
                download_size: dsize,
                repository: repo_uri.clone(),
                state: PkgState::NotInstalled,
                mark: PkgMark::None,
                essential: false,
                arch,
                is_orphan: false,
                is_repolocked: false,
                candidate_stale: false,
            },
        );
    }

    xbps_sys::xbps_object_release(keys as xbps_sys::xbps_object_t);
    0
}

/// `xbps_pkgdb_foreach_cb` callback: records each installed package.
///
/// # Safety
/// As `rpool_repo_cb`, with `obj` a pkgdb dictionary. Must never run on
/// more than one thread at a time (never pass it to a `_multi` foreach).
unsafe extern "C" fn pkgdb_cb(
    _xh: *mut xbps_sys::xbps_handle,
    obj: xbps_sys::xbps_object_t,
    _key: *const c_char,
    arg: *mut c_void,
    _done: *mut bool,
) -> c_int {
    let ht = &mut *arg.cast::<HashMap<String, Package>>();
    let dict = obj as xbps_sys::xbps_dictionary_t;

    let Some(pkgname) = dict_str(dict, "pkgname") else {
        return 0;
    };
    let pkgver = dict_str(dict, "pkgver");
    let ver = pkgver
        .as_deref()
        .map(|pv| extract_version(pv, &pkgname).to_string())
        .or_else(|| pkgver.clone())
        .unwrap_or_default();

    if !ht.contains_key(&pkgname) {
        let tags = dict_str_or_array_joined(dict, "tags").unwrap_or_default();
        let short_desc = dict_str(dict, "short_desc").unwrap_or_default();
        ht.insert(
            pkgname.clone(),
            Package {
                name: pkgname.clone(),
                short_desc,
                tags,
                maintainer: String::new(),
                mark: PkgMark::None,
                ..Default::default()
            },
        );
    }

    let Some(p) = ht.get_mut(&pkgname) else {
        eprintln!("caerus: expected package {pkgname} in hash table");
        return 0;
    };
    p.version_installed = Some(ver.clone());
    if let Some(repo) = dict_str(dict, "repository") {
        p.repository = Some(repo);
    }

    // pkgdb stores both modes as proplib booleans; a string getter yields None.
    p.is_repolocked = dict_bool(dict, "repolock");

    let mut essential: bool = false;
    xbps_sys::xbps_dictionary_get_bool(dict, cstr("essential").as_ptr(), &mut essential);
    p.essential = essential;

    if let Some(arch) = dict_str(dict, "architecture") {
        p.arch = Some(arch);
    }

    // pkgdb records interrupted transactions in "state"; such a package is
    // present but not usable, which is exactly what recovery needs to show.
    if matches!(
        dict_str(dict, "state").as_deref(),
        Some("unpacked" | "half-removed" | "broken")
    ) {
        p.state = PkgState::Broken;
        return 0;
    }

    if dict_bool(dict, "hold") {
        p.state = PkgState::OnHold;
        return 0;
    }

    if let Some(avail) = p.version_available.as_ref().filter(|_| !p.candidate_stale) {
        if &ver == avail {
            p.state = PkgState::Installed;
        } else {
            let cver = cstr(&ver);
            let cavail = cstr(avail);
            let cmp = xbps_sys::xbps_cmpver(cver.as_ptr(), cavail.as_ptr());
            p.state = if cmp < 0 {
                PkgState::Upgradable
            } else {
                PkgState::Installed
            };
        }
    } else {
        p.state = PkgState::Installed;
    }

    0
}

/// Reads a proplib boolean; an absent key is `false`.
unsafe fn dict_bool(dict: xbps_sys::xbps_dictionary_t, key: &str) -> bool {
    let mut v = false;
    xbps_sys::xbps_dictionary_get_bool(dict, cstr(key).as_ptr(), &mut v);
    v
}

fn do_reload(
    xh: &mut xbps_sys::xbps_handle,
    inited: &mut bool,
    last: &mut LastInventory,
) -> LoadResult {
    // SAFETY: `xh` is owned by the worker thread; it is ended before being
    // re-created, and the callbacks get a map that outlives each foreach.
    unsafe {
        if *inited {
            xbps_sys::xbps_rpool_release(xh);
            xbps_sys::xbps_end(xh);
        }
        *xh = new_xbps_handle();
        let r = xbps_sys::xbps_init(xh);
        if r != 0 {
            *inited = false;
            return LoadResult::Err(format!("xbps_init failed (errno {r})"));
        }
        *inited = true;

        load_inventory(xh, last)
    }
}

/// # Safety
/// `xh` must be a live handle owned by this thread.
unsafe fn load_inventory(xh: &mut xbps_sys::xbps_handle, last: &mut LastInventory) -> LoadResult {
    // libxbps can remove inaccessible repositories from the pool during
    // enumeration, so record the configured list before calling it.
    let mut configured = HashSet::new();
    if !xh.repositories.is_null() {
        for i in 0..xbps_sys::xbps_array_count(xh.repositories) {
            let mut uri = std::ptr::null();
            if xbps_sys::xbps_array_get_cstring_nocopy(xh.repositories, i, &mut uri)
                && !uri.is_null()
            {
                configured.insert(CStr::from_ptr(uri).to_string_lossy().into_owned());
            }
        }
    }

    let mut inventory = RepoInventory {
        best_match: xh.flags & (xbps_sys::XBPS_FLAG_BESTMATCH as i32) != 0,
        ..RepoInventory::default()
    };
    let rpool_rc = xbps_sys::xbps_rpool_foreach(
        xh,
        Some(rpool_repo_cb),
        std::ptr::from_mut(&mut inventory).cast(),
    );
    let failed: HashSet<_> = configured.difference(&inventory.loaded).collect();
    let warning = if !failed.is_empty() {
        let mut urls: Vec<_> = failed.iter().map(|uri| uri.as_str()).collect();
        urls.sort_unstable();
        Some(format!(
            "Could not read repository indexes for {}.",
            urls.join(", ")
        ))
    } else if rpool_rc != 0 {
        Some(format!(
            "Could not read all repository indexes (XBPS error {rpool_rc})."
        ))
    } else {
        None
    };
    // A cached candidate is safe to show as stale only when its configured
    // origin failed. Never restore candidates dropped from a healthy index
    // or belonging to a repository that the user has since disabled.
    restore_stale_candidates(&mut inventory.candidates, last, &failed);
    let mut ht = inventory.candidates.clone();
    crate::startup::trace(format_args!(
        "repositories read: {} package names",
        ht.len()
    ));
    // Not `xbps_pkgdb_foreach_cb_multi`: that runs `pkgdb_cb` on one
    // thread per core, all mutating `ht` at once. The single-threaded
    // walk is no slower here (well under a millisecond once pkgdb is
    // loaded).
    let pkgdb_rc =
        xbps_sys::xbps_pkgdb_foreach_cb(xh, Some(pkgdb_cb), std::ptr::from_mut(&mut ht).cast());
    // A missing pkgdb (a fresh root) is -ENOENT and correctly means
    // nothing is installed. Any other failure happened before a single
    // installed entry was read: publishing the repository-only rows
    // would show every installed package as not installed, so keep the
    // last good inventory and report the error instead.
    if pkgdb_rc != 0 && pkgdb_rc != -libc::ENOENT {
        return LoadResult::Err(format!(
            "could not read the installed-package database: {}",
            std::io::Error::from_raw_os_error(pkgdb_rc.abs())
        ));
    }

    for p in ht.values_mut().filter(|p| p.is_repolocked) {
        let copies = copies_for(&p.name, &inventory.candidates, &inventory.copies);
        apply_repolock(p, &copies);
    }

    crate::startup::trace("installed package metadata read");
    let orphans = xbps_sys::xbps_find_pkg_orphans(xh, std::ptr::null_mut());
    if !orphans.is_null() {
        let n = xbps_sys::xbps_array_count(orphans);
        for i in 0..n {
            let d = xbps_sys::xbps_array_get(orphans, i) as xbps_sys::xbps_dictionary_t;
            if let Some(name) = dict_str(d, "pkgname") {
                if let Some(p) = ht.get_mut(&name) {
                    p.is_orphan = true;
                }
            }
        }
        // Created for us by xbps_find_pkg_orphans.
        xbps_sys::xbps_object_release(orphans.cast());
    }

    last.candidates = inventory.candidates;
    last.copies = inventory.copies;
    let packages = ht.into_values().collect();
    if let Some(warning) = warning {
        return LoadResult::Partial(packages, warning);
    }
    LoadResult::Ok(packages)
}

fn get_deps(xh: &mut xbps_sys::xbps_handle, inited: bool, pkgname: &str) -> Option<Vec<String>> {
    if !inited || pkgname.is_empty() {
        return None;
    }
    // SAFETY: `xh` is initialized (checked above) and worker-owned; the
    // package dictionary and its array are borrowed from its caches.
    unsafe {
        let cname = cstr(pkgname);
        let mut d = xbps_sys::xbps_pkgdb_get_pkg(xh, cname.as_ptr());
        if d.is_null() {
            d = xbps_sys::xbps_rpool_get_pkg(xh, cname.as_ptr());
        }
        if d.is_null() {
            return None;
        }
        let deps = xbps_sys::xbps_dictionary_get(d, cstr("run_depends").as_ptr())
            as xbps_sys::xbps_array_t;
        if deps.is_null() {
            return None;
        }
        let n = xbps_sys::xbps_array_count(deps);
        if n == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let mut s: *const c_char = std::ptr::null();
            xbps_sys::xbps_array_get_cstring_nocopy(deps, i, &mut s);
            out.push(if s.is_null() {
                String::new()
            } else {
                bare_pkgname_from_dep(&CStr::from_ptr(s).to_string_lossy())
            });
        }
        Some(out)
    }
}

fn get_rdeps(xh: &mut xbps_sys::xbps_handle, inited: bool, pkgname: &str) -> Option<Vec<String>> {
    if !inited || pkgname.is_empty() {
        return None;
    }
    // SAFETY: as `get_deps`; the revdeps array is cached by the handle.
    unsafe {
        let cname = cstr(pkgname);
        let rdeps = xbps_sys::xbps_pkgdb_get_pkg_revdeps(xh, cname.as_ptr());
        if rdeps.is_null() {
            return None;
        }
        let n = xbps_sys::xbps_array_count(rdeps);
        if n == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            let mut s: *const c_char = std::ptr::null();
            xbps_sys::xbps_array_get_cstring_nocopy(rdeps, i, &mut s);
            out.push(if s.is_null() {
                String::new()
            } else {
                bare_pkgname_from_pkgver(&CStr::from_ptr(s).to_string_lossy())
            });
        }
        Some(out)
    }
}

fn get_rdeps_transitive_many(
    xh: &mut xbps_sys::xbps_handle,
    inited: bool,
    pkgnames: &[String],
) -> Option<Vec<(String, String)>> {
    if !inited || pkgnames.is_empty() {
        return None;
    }
    let mut visited: HashSet<String> = pkgnames.iter().cloned().collect();
    let mut out: Vec<(String, String)> = Vec::new();
    let mut frontier: Vec<String> = pkgnames.to_vec();

    while let Some(current) = frontier.pop() {
        let Some(rdeps) = get_rdeps(xh, inited, &current) else {
            continue;
        };
        for name in rdeps {
            if visited.contains(&name) {
                continue;
            }
            visited.insert(name.clone());
            out.push((name.clone(), current.clone()));
            frontier.push(name);
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn get_files(xh: &mut xbps_sys::xbps_handle, inited: bool, pkgname: &str) -> Option<Vec<String>> {
    if !inited || pkgname.is_empty() {
        return None;
    }
    // SAFETY: as `get_deps`; the files dictionary is ours and released
    // once read.
    unsafe {
        let cname = cstr(pkgname);
        let fd = xbps_sys::xbps_pkgdb_get_pkg_files(xh, cname.as_ptr());
        if fd.is_null() {
            return None;
        }
        let mut out = Vec::new();

        let files =
            xbps_sys::xbps_dictionary_get(fd, cstr("files").as_ptr()) as xbps_sys::xbps_array_t;
        if !files.is_null() {
            let n = xbps_sys::xbps_array_count(files);
            for i in 0..n {
                let e = xbps_sys::xbps_array_get(files, i) as xbps_sys::xbps_dictionary_t;
                if let Some(f) = dict_str(e, "file") {
                    out.push(f);
                }
            }
        }
        let links =
            xbps_sys::xbps_dictionary_get(fd, cstr("links").as_ptr()) as xbps_sys::xbps_array_t;
        if !links.is_null() {
            let n = xbps_sys::xbps_array_count(links);
            for i in 0..n {
                let e = xbps_sys::xbps_array_get(links, i) as xbps_sys::xbps_dictionary_t;
                if let Some(f) = dict_str(e, "file") {
                    let t = dict_str(e, "target").unwrap_or_else(|| "?".to_string());
                    out.push(format!("{f} -> {t}"));
                }
            }
        }
        let dirs =
            xbps_sys::xbps_dictionary_get(fd, cstr("dirs").as_ptr()) as xbps_sys::xbps_array_t;
        if !dirs.is_null() {
            let n = xbps_sys::xbps_array_count(dirs);
            for i in 0..n {
                let e = xbps_sys::xbps_array_get(dirs, i) as xbps_sys::xbps_dictionary_t;
                if let Some(f) = dict_str(e, "file") {
                    out.push(format!("{f}/"));
                }
            }
        }

        // Loaded from disk for us by xbps_pkgdb_get_pkg_files; every
        // string read from it was copied above.
        xbps_sys::xbps_object_release(fd.cast());

        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }
}

fn get_extra_info(
    xh: &mut xbps_sys::xbps_handle,
    inited: bool,
    pkgname: &str,
    last: &LastInventory,
) -> Option<PackageExtraInfo> {
    if !inited || pkgname.is_empty() {
        return None;
    }
    // SAFETY: as `get_deps`.
    unsafe {
        let cname = cstr(pkgname);
        let mut d = xbps_sys::xbps_pkgdb_get_pkg(xh, cname.as_ptr());
        let installed = !d.is_null();
        if d.is_null() {
            d = xbps_sys::xbps_rpool_get_pkg(xh, cname.as_ptr());
        }
        if d.is_null() {
            return None;
        }

        let homepage = dict_str(d, "homepage");
        let license = dict_str(d, "license");
        let repository = dict_str(d, "repository");

        let mut install_date = None;
        let mut has_automatic_install = false;
        let mut automatic_install = false;
        if installed {
            install_date = dict_str(d, "install-date");
            let mut v = false;
            has_automatic_install =
                xbps_sys::xbps_dictionary_get_bool(d, cstr("automatic-install").as_ptr(), &mut v);
            automatic_install = v;
        }

        let mut download_size: u64 = 0;
        xbps_sys::xbps_dictionary_get_uint64(d, cstr("filename-size").as_ptr(), &mut download_size);

        let provides = read_string_array(d, "provides");
        let conflicts = read_string_array(d, "conflicts");
        let replaces = read_string_array(d, "replaces");
        let shlib_requires = read_string_array(d, "shlib-requires");
        let shlib_provides = read_string_array(d, "shlib-provides");

        Some(PackageExtraInfo {
            homepage,
            license,
            repository: repository.clone(),
            installed_from: if installed { repository } else { None },
            installed,
            repo_copies: copies_for(pkgname, &last.candidates, &last.copies),
            install_date,
            apk_world_root: None,
            automatic_install,
            has_automatic_install,
            download_size,
            provides,
            conflicts,
            replaces,
            shlib_requires,
            shlib_provides,
        })
    }
}

fn bare_pkgname_from_dep(dep: &str) -> String {
    // SAFETY: `buf` is writable for `buf.len()` bytes and xbps NUL-terminates
    // it on success; `cdep` outlives the call.
    unsafe {
        let cdep = cstr(dep);
        let mut buf = [0 as c_char; 256];
        let ok = xbps_sys::xbps_pkgpattern_name(buf.as_mut_ptr(), buf.len(), cdep.as_ptr());
        if ok {
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        } else {
            dep.to_string()
        }
    }
}

fn bare_pkgname_from_pkgver(pkgver: &str) -> String {
    // SAFETY: as `bare_pkgname_from_dep`.
    unsafe {
        let c = cstr(pkgver);
        let mut buf = [0 as c_char; 256];
        let ok = xbps_sys::xbps_pkg_name(buf.as_mut_ptr(), buf.len(), c.as_ptr());
        if ok {
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        } else {
            pkgver.to_string()
        }
    }
}

fn process_deps_of(
    xh: &mut xbps_sys::xbps_handle,
    inited: bool,
    by_name: &HashMap<String, PkgState>,
    pkgname: &str,
    visited: &mut HashSet<String>,
    missing: &mut Vec<String>,
) {
    let Some(deps) = get_deps(xh, inited, pkgname) else {
        return;
    };
    for dep in deps {
        let dep_name = bare_pkgname_from_dep(&dep);
        if visited.contains(&dep_name) {
            continue;
        }
        let already_installed = matches!(
            by_name.get(&dep_name),
            Some(PkgState::Installed | PkgState::Upgradable | PkgState::OnHold | PkgState::Broken)
        );
        visited.insert(dep_name.clone());
        if !already_installed {
            missing.push(dep_name.clone());
            process_deps_of(xh, inited, by_name, &dep_name, visited, missing);
        }
    }
}

fn get_missing_deps(
    xh: &mut xbps_sys::xbps_handle,
    inited: bool,
    pkgname: &str,
    by_name: &HashMap<String, PkgState>,
) -> Option<Vec<String>> {
    if pkgname.is_empty() {
        return None;
    }
    let mut visited = HashSet::new();
    visited.insert(pkgname.to_string());
    let mut missing = Vec::new();
    process_deps_of(xh, inited, by_name, pkgname, &mut visited, &mut missing);
    if missing.is_empty() {
        None
    } else {
        Some(missing)
    }
}

use libc::{EAGAIN, EBUSY, EEXIST, ENODEV, ENOEXEC, ENOSPC};

/// The string elements of the array `dict[key]`, copied.
///
/// # Safety
/// As `dict_str`.
unsafe fn read_string_array(dict: xbps_sys::xbps_dictionary_t, key: &str) -> Vec<String> {
    let arr = xbps_sys::xbps_dictionary_get(dict, cstr(key).as_ptr()) as xbps_sys::xbps_array_t;
    if arr.is_null() {
        return Vec::new();
    }
    let n = xbps_sys::xbps_array_count(arr);
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let mut s: *const c_char = std::ptr::null();
        xbps_sys::xbps_array_get_cstring_nocopy(arr, i, &mut s);
        if !s.is_null() {
            out.push(CStr::from_ptr(s).to_string_lossy().into_owned());
        }
    }
    out
}

fn preview_transaction(ops: &[PreviewOp]) -> Result<TransactionPreview, TransactionError> {
    // SAFETY: a handle private to this call, initialized before use and
    // ended exactly once.
    unsafe {
        let mut xh = new_xbps_handle();
        let r = xbps_sys::xbps_init(&mut xh);
        if r != 0 {
            return Err(TransactionError::Other(format!(
                "xbps_init failed: {}",
                std::io::Error::from_raw_os_error(r)
            )));
        }
        let result = run_preview_ops(&mut xh, ops);
        // `xbps_end` does not free the transaction a preview builds; the
        // result above already owns copies of everything it read from it.
        if !xh.transd.is_null() {
            xbps_sys::xbps_object_release(xh.transd.cast());
            xh.transd = std::ptr::null_mut();
        }
        xbps_sys::xbps_rpool_release(&mut xh);
        xbps_sys::xbps_end(&mut xh);
        result
    }
}

/// Enqueues `ops` on `xh`'s transaction and reads back the prepared plan.
///
/// # Safety
/// `xh` is initialized and used only by this thread.
unsafe fn run_preview_ops(
    xh: &mut xbps_sys::xbps_handle,
    ops: &[PreviewOp],
) -> Result<TransactionPreview, TransactionError> {
    let mut op_errors = Vec::new();
    for op in ops {
        let (name, code) = match op {
            PreviewOp::UpdateAll => (
                "full system upgrade",
                xbps_sys::xbps_transaction_update_packages(xh),
            ),
            PreviewOp::Install(name) | PreviewOp::Update(name) => (
                name.as_str(),
                xbps_sys::xbps_transaction_install_pkg(xh, cstr(name).as_ptr(), false),
            ),
            PreviewOp::Reinstall(name) => (
                name.as_str(),
                xbps_sys::xbps_transaction_install_pkg(xh, cstr(name).as_ptr(), true),
            ),
            PreviewOp::Remove(name) => (
                name.as_str(),
                xbps_sys::xbps_transaction_remove_pkg(xh, cstr(name).as_ptr(), false),
            ),
            PreviewOp::Purge(name) => (
                name.as_str(),
                xbps_sys::xbps_transaction_remove_pkg(xh, cstr(name).as_ptr(), true),
            ),
        };
        if !preview_enqueue_succeeded(op, code) {
            op_errors.push(format!(
                "{}: {}",
                name,
                std::io::Error::from_raw_os_error(code)
            ));
        }
    }
    if !op_errors.is_empty() {
        return Err(TransactionError::Other(op_errors.join("; ")));
    }

    let r = xbps_sys::xbps_transaction_prepare(xh);
    if r != 0 {
        return Err(match r {
            ENODEV => TransactionError::MissingDeps(read_string_array(xh.transd, "missing_deps")),
            ENOEXEC => {
                TransactionError::MissingShlibs(read_string_array(xh.transd, "missing_shlibs"))
            }
            EAGAIN => TransactionError::Conflicts(read_string_array(xh.transd, "conflicts")),
            ENOSPC => {
                let mut need: u64 = 0;
                let mut free: u64 = 0;
                xbps_sys::xbps_dictionary_get_uint64(
                    xh.transd,
                    cstr("total-installed-size").as_ptr(),
                    &mut need,
                );
                xbps_sys::xbps_dictionary_get_uint64(
                    xh.transd,
                    cstr("disk-free-size").as_ptr(),
                    &mut free,
                );
                TransactionError::NotEnoughSpace { need, free }
            }
            _ => TransactionError::Other(format!("{}", std::io::Error::from_raw_os_error(r))),
        });
    }

    let transd = xh.transd;
    let mut preview = TransactionPreview::default();
    xbps_sys::xbps_dictionary_get_uint64(
        transd,
        cstr("total-download-size").as_ptr(),
        &mut preview.total_download_size,
    );
    xbps_sys::xbps_dictionary_get_uint64(
        transd,
        cstr("total-installed-size").as_ptr(),
        &mut preview.total_installed_size,
    );
    xbps_sys::xbps_dictionary_get_uint64(
        transd,
        cstr("total-removed-size").as_ptr(),
        &mut preview.total_removed_size,
    );
    xbps_sys::xbps_dictionary_get_uint32(
        transd,
        cstr("total-download-pkgs").as_ptr(),
        &mut preview.download_pkgs,
    );
    xbps_sys::xbps_dictionary_get_uint32(
        transd,
        cstr("total-install-pkgs").as_ptr(),
        &mut preview.install_pkgs,
    );
    xbps_sys::xbps_dictionary_get_uint32(
        transd,
        cstr("total-update-pkgs").as_ptr(),
        &mut preview.update_pkgs,
    );
    xbps_sys::xbps_dictionary_get_uint32(
        transd,
        cstr("total-remove-pkgs").as_ptr(),
        &mut preview.remove_pkgs,
    );
    xbps_sys::xbps_dictionary_get_uint32(
        transd,
        cstr("total-hold-pkgs").as_ptr(),
        &mut preview.hold_pkgs,
    );

    // Resolved once, not per prepared package.
    let update_all = ops.iter().any(|op| matches!(op, PreviewOp::UpdateAll));
    let requested_names: std::collections::HashSet<&str> = ops
        .iter()
        .filter_map(|op| match op {
            PreviewOp::UpdateAll => None,
            PreviewOp::Install(n)
            | PreviewOp::Update(n)
            | PreviewOp::Reinstall(n)
            | PreviewOp::Remove(n)
            | PreviewOp::Purge(n) => Some(n.as_str()),
        })
        .collect();
    let packages =
        xbps_sys::xbps_dictionary_get(transd, cstr("packages").as_ptr()) as xbps_sys::xbps_array_t;
    if !packages.is_null() {
        let n = xbps_sys::xbps_array_count(packages);
        for i in 0..n {
            let pkgd = xbps_sys::xbps_array_get(packages, i) as xbps_sys::xbps_dictionary_t;
            if pkgd.is_null() {
                continue;
            }
            let pkgname = dict_str(pkgd, "pkgname").unwrap_or_default();
            let pkgver = dict_str(pkgd, "pkgver").unwrap_or_default();
            let mut ttype: u8 = 0;
            xbps_sys::xbps_dictionary_get_uint8(pkgd, cstr("transaction").as_ptr(), &mut ttype);
            // The confirmation dialog renders nothing for an action it cannot
            // name, so an incomplete plan must not look like a valid one.
            if pkgname.is_empty()
                || pkgver.is_empty()
                || TransAction::from_raw(ttype) == TransAction::Unknown
            {
                return Err(TransactionError::Other(format!(
                    "the transaction contains an entry Caerus cannot display \
                     (package \"{pkgname}\", action {ttype}); nothing was changed"
                )));
            }
            let mut installed_size: u64 = 0;
            xbps_sys::xbps_dictionary_get_uint64(
                pkgd,
                cstr("installed_size").as_ptr(),
                &mut installed_size,
            );
            let mut download_size: u64 = 0;
            xbps_sys::xbps_dictionary_get_uint64(
                pkgd,
                cstr("filename-size").as_ptr(),
                &mut download_size,
            );
            let installed = xbps_sys::xbps_pkgdb_get_pkg(xh, cstr(&pkgname).as_ptr());
            let previous_version = if installed.is_null() {
                None
            } else {
                dict_str(installed, "pkgver").map(|v| extract_version(&v, &pkgname).to_owned())
            };
            let previous_size = if installed.is_null() {
                None
            } else {
                let mut size = 0;
                xbps_sys::xbps_dictionary_get_uint64(
                    installed,
                    cstr("installed_size").as_ptr(),
                    &mut size,
                )
                .then_some(size)
            };
            preview.disk_size_change += crate::backend::transaction_preview::installed_delta(
                TransAction::from_raw(ttype),
                previous_size,
                installed_size,
            );
            let requested = (update_all && TransAction::from_raw(ttype) != TransAction::Install)
                || requested_names.contains(pkgname.as_str());
            let version = extract_version(&pkgver, &pkgname).to_owned();
            preview.items.push(TransactionPreviewItem {
                previous_version,
                requested,
                pkgname,
                pkgver: version,
                action: TransAction::from_raw(ttype),
                installed_size,
                download_size,
            });
        }
    }

    Ok(preview)
}

fn preview_enqueue_succeeded(op: &PreviewOp, code: c_int) -> bool {
    // update-all can leave an xbps self-update transaction ready while
    // reporting that the remaining packages need a later pass.
    code == 0 || code == EEXIST || (matches!(op, PreviewOp::UpdateAll) && code == EBUSY)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(repo: &str, version: &str) -> Package {
        Package {
            name: "foo".into(),
            repository: Some(repo.into()),
            version_available: Some(version.into()),
            ..Package::default()
        }
    }

    fn copy(repo: &str, version: &str) -> RepoCopy {
        RepoCopy {
            repository: repo.into(),
            version: version.into(),
        }
    }

    /// Feeds `(repo, version)` pairs through the enumeration logic in order.
    fn enumerate(repos: &[(&str, &str)], best_match: bool) -> (Package, RepoCopies) {
        let mut copies = RepoCopies::new();
        let mut current: Option<Package> = None;
        for (repo, version) in repos {
            if note_repo_copy(
                &mut copies,
                current.as_ref(),
                "foo",
                copy(repo, version),
                best_match,
            ) {
                current = Some(candidate(repo, version));
            }
        }
        (current.unwrap(), copies)
    }

    fn locked(repo: &str, installed: &str, avail: &str, copies: &[RepoCopy]) -> Package {
        let mut p = Package {
            version_installed: Some(installed.into()),
            state: PkgState::Installed,
            is_repolocked: true,
            ..candidate(repo, avail)
        };
        p.repository = Some(repo.into());
        apply_repolock(&mut p, copies);
        p
    }

    #[test]
    fn repolock_uses_the_locked_repository_copy_in_either_order() {
        for repos in [
            [("local", "1.0_1"), ("mirror", "2.0_1")],
            [("mirror", "2.0_1"), ("local", "1.0_1")],
        ] {
            let (best, copies) = enumerate(&repos, true);
            assert_eq!(best.version_available.as_deref(), Some("2.0_1"));
            let mut p = Package {
                version_available: best.version_available.clone(),
                state: PkgState::Upgradable,
                ..locked("local", "1.0_1", "2.0_1", &[])
            };
            apply_repolock(&mut p, &copies["foo"]);
            assert_eq!(p.version_available.as_deref(), Some("1.0_1"));
            assert_eq!(p.state, PkgState::Installed);
            // Both copies stay in the detail list.
            assert_eq!(copies["foo"].len(), 2);
        }
    }

    #[test]
    fn repolock_keeps_upgrade_from_the_locked_repository_and_ignores_unlocked() {
        let copies = [copy("local", "2.0_1"), copy("mirror", "3.0_1")];
        let p = locked("local", "1.0_1", "3.0_1", &copies);
        assert_eq!(p.version_available.as_deref(), Some("2.0_1"));
        assert_eq!(p.state, PkgState::Upgradable);
        let mut unlocked = candidate("local", "3.0_1");
        unlocked.version_installed = Some("1.0_1".into());
        unlocked.state = PkgState::Upgradable;
        apply_repolock(&mut unlocked, &copies);
        assert_eq!(unlocked.version_available.as_deref(), Some("3.0_1"));
    }

    #[test]
    fn repolock_without_a_copy_in_the_locked_repository_is_not_upgradable() {
        // Only another repository offers foo (a lone candidate).
        let p = locked("local", "1.0_1", "2.0_1", &[copy("mirror", "2.0_1")]);
        assert_eq!(p.version_available, None);
        assert_eq!(p.state, PkgState::Installed);
        // Several repositories, none of them the locked one.
        let copies = [copy("mirror", "2.0_1"), copy("other", "3.0_1")];
        let mut p = Package {
            state: PkgState::Upgradable,
            ..locked("local", "1.0_1", "3.0_1", &[])
        };
        apply_repolock(&mut p, &copies);
        assert_eq!(p.version_available, None);
        assert_eq!(p.state, PkgState::Installed);
    }

    #[test]
    fn first_repository_wins_without_best_match() {
        let (p, copies) = enumerate(&[("local", "1.0_1"), ("mirror", "2.0_1")], false);
        assert_eq!(p.repository.as_deref(), Some("local"));
        assert_eq!(p.version_available.as_deref(), Some("1.0_1"));
        assert_eq!(
            copies["foo"],
            [copy("local", "1.0_1"), copy("mirror", "2.0_1")]
        );
    }

    #[test]
    fn best_match_picks_the_highest_version() {
        let (p, copies) = enumerate(&[("a", "1.0_1"), ("b", "2.0_1"), ("c", "1.5_1")], true);
        assert_eq!(p.repository.as_deref(), Some("b"));
        assert_eq!(p.version_available.as_deref(), Some("2.0_1"));
        assert_eq!(
            copies["foo"],
            [copy("a", "1.0_1"), copy("b", "2.0_1"), copy("c", "1.5_1")]
        );
    }

    #[test]
    fn best_match_tie_keeps_the_earlier_repository() {
        let (p, _) = enumerate(&[("a", "1.0_1"), ("b", "1.0_1")], true);
        assert_eq!(p.repository.as_deref(), Some("a"));
    }

    #[test]
    fn single_copy_is_not_stored_but_still_listed() {
        let (p, copies) = enumerate(&[("only", "1.0_1")], true);
        assert!(copies.is_empty());
        let candidates = HashMap::from([("foo".to_string(), p)]);
        assert_eq!(
            copies_for("foo", &candidates, &copies),
            [copy("only", "1.0_1")]
        );
        assert!(copies_for("missing", &candidates, &copies).is_empty());
    }

    #[test]
    fn stale_candidate_is_restored_only_for_failed_repositories() {
        let mut old = candidate("down", "1.0_1");
        old.name = "foo".into();
        let last = LastInventory {
            candidates: HashMap::from([
                ("foo".to_string(), old.clone()),
                ("bar".to_string(), candidate("up", "1.0_1")),
                ("baz".to_string(), old),
            ]),
            copies: HashMap::from([(
                "foo".to_string(),
                vec![copy("down", "1.0_1"), copy("up", "1.1_1")],
            )]),
        };
        let down = "down".to_string();
        let failed = HashSet::from([&down]);
        // `baz` is offered by a healthy repository now and must stay as is.
        let mut candidates = HashMap::from([("baz".to_string(), candidate("up", "2.0_1"))]);
        restore_stale_candidates(&mut candidates, &last, &failed);
        assert!(candidates["foo"].candidate_stale);
        assert!(!candidates.contains_key("bar"));
        assert!(!candidates["baz"].candidate_stale);
        assert_eq!(candidates["baz"].repository.as_deref(), Some("up"));
        // The cached copy is unverified, so it is not listed as available.
        let none = RepoCopies::new();
        assert!(copies_for("foo", &candidates, &none).is_empty());
    }

    // Run in a child: a regression must never close the test runner's stdin.
    #[test]
    fn read_only_handles_preserve_stdin_and_inotify() {
        const CHILD: &str = "CAERUS_TEST_XBPS_FDS";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "backend::xbps_ffi::tests::read_only_handles_preserve_stdin_and_inotify",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{stdout}");
            // A stale filter matches nothing and "passes" with zero tests.
            assert!(
                stdout.contains("1 passed"),
                "the child ran no test:\n{stdout}"
            );
            return;
        }
        unsafe {
            assert!(libc::fcntl(0, libc::F_GETFD) >= 0);
            for _ in 0..3 {
                let mut handle = new_xbps_handle();
                assert_eq!(xbps_sys::xbps_init(&mut handle), 0);
                xbps_sys::xbps_end(&mut handle);
                assert!(libc::fcntl(0, libc::F_GETFD) >= 0, "XBPS closed stdin");
            }
            let watcher = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            assert!(watcher >= 0);
            assert_eq!(libc::dup2(watcher, 0), 0);
            if watcher != 0 {
                libc::close(watcher);
            }
            for _ in 0..3 {
                let _ = preview_transaction(&[]);
                let path = cstr("/tmp");
                assert!(
                    libc::inotify_add_watch(0, path.as_ptr(), libc::IN_CREATE) >= 0,
                    "transaction preview closed the inotify descriptor"
                );
            }
        }
    }

    #[test]
    #[ignore = "reads installed XBPS metadata; run explicitly with --ignored --test-threads=1"]
    fn installed_metadata_selection_stress() {
        let mut handle = new_xbps_handle();
        let mut inited = false;
        let LoadResult::Ok(packages) =
            do_reload(&mut handle, &mut inited, &mut LastInventory::default())
        else {
            panic!("cannot load the installed package inventory");
        };
        let installed: Vec<_> = packages
            .into_iter()
            .filter(|p| p.state != PkgState::NotInstalled)
            .take(20)
            .collect();
        assert!(!installed.is_empty());
        for _ in 0..5 {
            for pkg in &installed {
                assert!(
                    get_extra_info(&mut handle, inited, &pkg.name, &LastInventory::default())
                        .is_some()
                );
                let _ = get_deps(&mut handle, inited, &pkg.name);
                let _ = get_rdeps(&mut handle, inited, &pkg.name);
                let _ = get_files(&mut handle, inited, &pkg.name);
            }
        }
        unsafe {
            xbps_sys::xbps_rpool_release(&mut handle);
            xbps_sys::xbps_end(&mut handle);
        }
    }

    #[test]
    #[ignore = "requires XBPS commands; uses an isolated package root and local repositories"]
    fn installed_inventory_survives_repository_failure_and_recovers() {
        use std::{fs, path::Path, process::Command};

        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        fn run(dir: &Path, command: &str, args: &[&str]) {
            let output = Command::new(command)
                .current_dir(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{command} {args:?}: {output:?}");
        }

        fn add_package(repo: &Path, name: &str, version: &str) {
            let pkgver = format!("{name}-{version}");
            fs::create_dir_all(repo.join("files")).unwrap();
            fs::write(repo.join("files").join(name), "fixture").unwrap();
            run(
                repo,
                "xbps-create",
                &["-A", "noarch", "-n", &pkgver, "-s", "fixture", "files"],
            );
            run(
                repo,
                "xbps-rindex",
                &["-a", &format!("{pkgver}.noarch.xbps")],
            );
        }

        fn copy_path(target: &mut [c_char], path: &Path) {
            let value = cstr(path.to_str().unwrap());
            for (dst, src) in target.iter_mut().zip(value.as_bytes_with_nul()) {
                *dst = *src as c_char;
            }
        }

        let temp =
            std::env::temp_dir().join(format!("caerus-xbps-inventory-{}", std::process::id()));
        fs::create_dir(&temp).unwrap();
        let _scratch = Scratch(temp.clone());
        let root = temp.join("root");
        let primary = temp.join("primary");
        let other = temp.join("other");
        let config = temp.join("config");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&config).unwrap();
        fs::write(
            config.join("10-fixtures.conf"),
            format!(
                "repository={}\nrepository={}\n",
                primary.display(),
                other.display(),
            ),
        )
        .unwrap();
        add_package(&primary, "caerus-xbps-inventory-test", "1_1");
        run(
            &temp,
            "xbps-install",
            &[
                "-y",
                "-r",
                root.to_str().unwrap(),
                "-i",
                "--repository",
                primary.to_str().unwrap(),
                "--",
                "caerus-xbps-inventory-test",
            ],
        );
        add_package(&primary, "caerus-xbps-inventory-test", "2_1");
        add_package(&other, "caerus-healthy-candidate", "1_1");

        let mut last = LastInventory::default();
        let reload = |last: &mut LastInventory| unsafe {
            let mut handle = new_xbps_handle();
            copy_path(&mut handle.rootdir, &root);
            copy_path(&mut handle.confdir, &config);
            copy_path(&mut handle.sysconfdir, &config);
            assert_eq!(xbps_sys::xbps_init(&mut handle), 0);
            let result = load_inventory(&mut handle, last);
            xbps_sys::xbps_rpool_release(&mut handle);
            xbps_sys::xbps_end(&mut handle);
            result
        };
        let assert_installed = |packages: &[Package], stale: bool| {
            let installed = packages
                .iter()
                .find(|p| p.name == "caerus-xbps-inventory-test")
                .unwrap();
            let healthy = packages
                .iter()
                .find(|p| p.name == "caerus-healthy-candidate")
                .unwrap();
            assert_eq!(installed.version_installed.as_deref(), Some("1_1"));
            assert_eq!(installed.version_available.as_deref(), Some("2_1"));
            assert_eq!(installed.candidate_stale, stale);
            assert_eq!(
                installed.state,
                if stale {
                    PkgState::Installed
                } else {
                    PkgState::Upgradable
                }
            );
            assert!(!healthy.candidate_stale);
        };

        let LoadResult::Ok(packages) = reload(&mut last) else {
            panic!("initial inventory incomplete")
        };
        assert_installed(&packages, false);
        assert_eq!(
            copies_for("caerus-xbps-inventory-test", &last.candidates, &last.copies),
            [copy(primary.to_str().unwrap(), "2_1")]
        );
        let parked = temp.join("primary-parked");
        fs::rename(&primary, &parked).unwrap();
        let LoadResult::Partial(packages, warning) = reload(&mut last) else {
            panic!("missing repository was not reported");
        };
        assert!(
            copies_for("caerus-xbps-inventory-test", &last.candidates, &last.copies).is_empty(),
            "a cached copy must not be listed as available"
        );
        assert!(warning.contains(primary.to_str().unwrap()), "{warning}");
        assert_installed(&packages, true);
        fs::rename(&parked, &primary).unwrap();
        let LoadResult::Ok(packages) = reload(&mut last) else {
            panic!("inventory did not recover")
        };
        assert_installed(&packages, false);
    }

    #[test]
    fn version_comparison_is_numeric_not_lexicographic() {
        use std::cmp::Ordering;
        assert_eq!(compare_versions("1.9_1", "1.10_1"), Ordering::Less);
        assert_eq!(compare_versions("1.10_1", "1.9_1"), Ordering::Greater);
        assert_eq!(compare_versions("2.0_1", "2.0_1"), Ordering::Equal);
        assert_eq!(compare_versions("1.0_2", "1.0_10"), Ordering::Less);
    }

    #[test]
    fn only_full_upgrade_accepts_self_update_prepare_boundary() {
        assert!(preview_enqueue_succeeded(&PreviewOp::UpdateAll, EBUSY));
        assert!(!preview_enqueue_succeeded(
            &PreviewOp::Install("xbps".into()),
            EBUSY
        ));
        assert!(preview_enqueue_succeeded(&PreviewOp::UpdateAll, EEXIST));
    }
}

#[test]
fn review_native_boolean_package_modes_survive_inventory_load() {
    // XBPS writes these pkgdb properties as proplib booleans.
    let mut packages: HashMap<String, Package> = HashMap::new();
    unsafe {
        let dict = xbps_sys::xbps_dictionary_create();
        assert!(!dict.is_null());
        assert!(xbps_sys::xbps_dictionary_set_cstring(
            dict,
            c"pkgname".as_ptr(),
            c"fixture".as_ptr()
        ));
        assert!(xbps_sys::xbps_dictionary_set_bool(
            dict,
            c"hold".as_ptr(),
            true
        ));
        assert!(xbps_sys::xbps_dictionary_set_bool(
            dict,
            c"repolock".as_ptr(),
            true
        ));
        // The callback reads only the dictionary and the map during this call.
        pkgdb_cb(
            std::ptr::null_mut(),
            dict.cast(),
            std::ptr::null(),
            std::ptr::from_mut(&mut packages).cast(),
            std::ptr::null_mut(),
        );
        xbps_sys::xbps_object_release(dict.cast());
    }
    let package = &packages["fixture"];
    assert_eq!(
        (package.state, package.is_repolocked),
        (PkgState::OnHold, true)
    );
}

#[test]
fn review_incomplete_package_states_are_not_reported_as_installed() {
    for (state, expected) in [
        ("installed", PkgState::Installed),
        ("unpacked", PkgState::Broken),
        ("half-removed", PkgState::Broken),
    ] {
        let mut packages: HashMap<String, Package> = HashMap::new();
        unsafe {
            let dict = xbps_sys::xbps_dictionary_create();
            assert!(xbps_sys::xbps_dictionary_set_cstring(
                dict,
                c"pkgname".as_ptr(),
                c"fixture".as_ptr()
            ));
            let value = cstr(state);
            assert!(xbps_sys::xbps_dictionary_set_cstring(
                dict,
                c"state".as_ptr(),
                value.as_ptr()
            ));
            pkgdb_cb(
                std::ptr::null_mut(),
                dict.cast(),
                std::ptr::null(),
                std::ptr::from_mut(&mut packages).cast(),
                std::ptr::null_mut(),
            );
            xbps_sys::xbps_object_release(dict.cast());
        }
        assert_eq!(packages["fixture"].state, expected, "state {state}");
    }
}
