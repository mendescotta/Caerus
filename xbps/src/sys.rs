// SPDX-License-Identifier: GPL-3.0-or-later
//! Every call into libxbps.
//!
//! libxbps checks the type of an object before it reads it, and answers null,
//! zero or false for null and for another type.

use crate::turn::Turn;
use std::cell::UnsafeCell;
use std::cmp::Ordering;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{self, NonNull};

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    clippy::undocumented_unsafe_blocks,
    dead_code,
    non_camel_case_types,
    unreachable_pub,
    reason = "generated"
)]
mod bindings {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}
use bindings as xbps;

const NAME_SIZE: usize = 256;

/// The package root and the configuration folder to use.
#[derive(Debug, Clone, Copy)]
pub struct Location<'a> {
    pub root: &'a Path,
    pub config: &'a Path,
}

/// An open package database with its repositories.
pub struct Handle {
    // Boxed: repositories in the pool point back to it.
    raw: Box<UnsafeCell<xbps::xbps_handle>>,
    _turn: Turn,
}

/// One repository and its packages by name.
pub struct Repository<'h> {
    pub uri: String,
    pub packages: Object<'h>,
}

/// A counted reference to a libxbps object. Its strings may belong to the
/// handle, so it cannot outlive it.
pub struct Object<'h> {
    raw: NonNull<c_void>,
    handle: PhantomData<&'h Handle>,
}

impl Handle {
    /// Opens the database at `location`, or the system's own.
    ///
    /// # Errors
    /// libxbps cannot read its configuration, or a path is too long.
    pub fn open(location: Option<Location<'_>>) -> io::Result<Self> {
        let turn = Turn::wait();
        let mut raw = xbps::xbps_handle {
            // Zero would make libxbps close standard input.
            #[cfg(xbps_has_lock_fd)]
            lock_fd: -1,
            ..Default::default()
        };
        if let Some(location) = location {
            copy_path(&mut raw.rootdir, location.root)?;
            copy_path(&mut raw.confdir, location.config)?;
            copy_path(&mut raw.sysconfdir, location.config)?;
        }
        let raw = Box::new(UnsafeCell::new(raw));
        // SAFETY: the handle is new, and `turn` keeps other threads out.
        check(unsafe { xbps::xbps_init(raw.get()) })?;
        Ok(Self { raw, _turn: turn })
    }

    /// Whether the highest version wins over the first repository.
    #[must_use]
    pub fn prefers_highest_version(&self) -> bool {
        u32::try_from(self.fields().flags).is_ok_and(|flags| flags & xbps::XBPS_FLAG_BESTMATCH != 0)
    }

    /// The configured repositories. `repositories` drops those it cannot open.
    #[must_use]
    pub fn configured_repositories(&self) -> Vec<String> {
        let list = self.share(self.fields().repositories.cast());
        list.map_or_else(Vec::new, |list| {
            list.items().iter().filter_map(Object::text).collect()
        })
    }

    /// Every repository that can be read, in configured order, and the error
    /// that ended the walk.
    pub fn repositories(&self) -> (Vec<Repository<'_>>, io::Result<()>) {
        let mut found: Vec<Repository<'_>> = Vec::new();
        let list = ptr::from_mut(&mut found).cast();
        // SAFETY: `add_repository` expects this list, which outlives the call.
        let code = unsafe { xbps::xbps_rpool_foreach(self.raw.get(), Some(add_repository), list) };
        (found, check(code))
    }

    /// Every installed package.
    ///
    /// # Errors
    /// The database is missing or cannot be read.
    pub fn installed(&self) -> io::Result<Vec<Object<'_>>> {
        let mut found: Vec<Object<'_>> = Vec::new();
        let list = ptr::from_mut(&mut found).cast();
        // SAFETY: `add_package` expects this list, which outlives the call, and
        // this walk calls it from this thread only.
        let code = unsafe { xbps::xbps_pkgdb_foreach_cb(self.raw.get(), Some(add_package), list) };
        check(code)?;
        Ok(found)
    }

    /// Installed packages that nothing needs any more.
    #[must_use]
    pub fn orphans(&self) -> Vec<Object<'_>> {
        // SAFETY: the handle is open; null asks for every orphan.
        let found = unsafe { xbps::xbps_find_pkg_orphans(self.raw.get(), ptr::null_mut()) };
        self.own(found.cast())
            .map_or_else(Vec::new, |list| list.items())
    }

    #[must_use]
    pub fn installed_package(&self, name: &str) -> Option<Object<'_>> {
        self.share(self.find(xbps::xbps_pkgdb_get_pkg, name))
    }

    #[must_use]
    pub fn available_package(&self, name: &str) -> Option<Object<'_>> {
        self.share(self.find(xbps::xbps_rpool_get_pkg, name))
    }

    /// The installed packages that depend on `name`.
    #[must_use]
    pub fn dependents(&self, name: &str) -> Option<Object<'_>> {
        self.share(self.find(xbps::xbps_pkgdb_get_pkg_revdeps, name))
    }

    /// The file list of an installed package.
    #[must_use]
    pub fn package_files(&self, name: &str) -> Option<Object<'_>> {
        self.own(self.find(xbps::xbps_pkgdb_get_pkg_files, name))
    }

    /// Adds an installation or update of `name` to the transaction.
    ///
    /// # Errors
    /// libxbps refuses the package.
    pub fn install(&mut self, name: &str, reinstall: bool) -> io::Result<()> {
        self.enqueue(xbps::xbps_transaction_install_pkg, name, reinstall)
    }

    /// Adds the removal of `name`, and of what only it needed if `recursive`.
    ///
    /// # Errors
    /// libxbps refuses the package.
    pub fn remove(&mut self, name: &str, recursive: bool) -> io::Result<()> {
        self.enqueue(xbps::xbps_transaction_remove_pkg, name, recursive)
    }

    /// Adds every available update to the transaction.
    ///
    /// # Errors
    /// There is nothing to update, or libxbps must update itself first.
    pub fn update_all(&mut self) -> io::Result<()> {
        // SAFETY: the handle is open.
        check(unsafe { xbps::xbps_transaction_update_packages(self.raw.get()) })
    }

    /// Resolves the transaction. Changes nothing on the system.
    ///
    /// # Errors
    /// The transaction cannot be carried out; `transaction` has the reason.
    pub fn prepare(&mut self) -> io::Result<()> {
        // SAFETY: the handle is open.
        check(unsafe { xbps::xbps_transaction_prepare(self.raw.get()) })
    }

    #[must_use]
    pub fn transaction(&self) -> Option<Object<'_>> {
        self.share(self.fields().transd.cast())
    }

    fn fields(&self) -> &xbps::xbps_handle {
        // SAFETY: callers copy a field before the next call into libxbps, and
        // no other thread can reach the handle.
        unsafe { &*self.raw.get() }
    }

    fn find<T>(
        &self,
        lookup: unsafe extern "C" fn(*mut xbps::xbps_handle, *const c_char) -> *mut T,
        name: &str,
    ) -> *mut c_void {
        let Ok(name) = CString::new(name) else {
            return ptr::null_mut();
        };
        // SAFETY: `lookup` is a libxbps function that reads the name.
        unsafe { lookup(self.raw.get(), name.as_ptr()) }.cast()
    }

    fn enqueue(
        &mut self,
        action: unsafe extern "C" fn(*mut xbps::xbps_handle, *const c_char, bool) -> c_int,
        name: &str,
        option: bool,
    ) -> io::Result<()> {
        let name = CString::new(name)?;
        // SAFETY: `action` is a libxbps function that copies the name.
        check(unsafe { action(self.raw.get(), name.as_ptr(), option) })
    }

    /// Takes an object that belongs to the handle.
    fn share(&self, raw: *mut c_void) -> Option<Object<'_>> {
        Object::share(raw)
    }

    /// Takes an object that libxbps made for the caller.
    #[expect(clippy::unused_self, reason = "gives the object its lifetime")]
    fn own(&self, raw: *mut c_void) -> Option<Object<'_>> {
        Object::own(raw)
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // libxbps leaves a transaction to its caller.
        let transaction = Object::own(self.fields().transd.cast());
        // SAFETY: the pool may point to this handle, so it goes first.
        unsafe { xbps::xbps_rpool_release(self.raw.get()) };
        // SAFETY: the handle was opened once and ends once. No object is left:
        // each borrows the handle, except `transaction`, which is only released.
        unsafe { xbps::xbps_end(self.raw.get()) };
        drop(transaction);
    }
}

impl<'h> Object<'h> {
    fn own(raw: *mut c_void) -> Option<Self> {
        Some(Self {
            raw: NonNull::new(raw)?,
            handle: PhantomData,
        })
    }

    fn share(raw: *mut c_void) -> Option<Self> {
        let object = Self::own(raw)?;
        // SAFETY: libxbps returned this object and still holds it.
        unsafe { xbps::xbps_object_retain(raw) };
        Some(object)
    }

    #[must_use]
    pub fn text(&self) -> Option<String> {
        // SAFETY: the object is live.
        copy_text(unsafe { xbps::xbps_string_cstring_nocopy(self.raw.as_ptr().cast()) })
    }

    #[must_use]
    pub fn items(&self) -> Vec<Object<'h>> {
        let array = self.raw.as_ptr().cast();
        // SAFETY: the object is live.
        let count = unsafe { xbps::xbps_array_count(array) };
        (0..count)
            // SAFETY: the object is live, and the index is checked.
            .filter_map(|index| Self::share(unsafe { xbps::xbps_array_get(array, index) }))
            .collect()
    }

    #[must_use]
    pub fn get(&self, key: &CStr) -> Option<Object<'h>> {
        // SAFETY: the object is live, and the key is only read.
        Self::share(unsafe { xbps::xbps_dictionary_get(self.raw.as_ptr().cast(), key.as_ptr()) })
    }

    /// The keys of a dictionary with their values.
    #[must_use]
    pub fn entries(&self) -> Vec<(String, Object<'h>)> {
        let dictionary = self.raw.as_ptr().cast();
        // SAFETY: the object is live. The caller owns the new array.
        let keys = Self::own(unsafe { xbps::xbps_dictionary_all_keys(dictionary) }.cast());
        let keys = keys.map_or_else(Vec::new, |keys| keys.items());
        let entry = |key: &Object<'h>| {
            let key = key.raw.as_ptr().cast();
            // SAFETY: `key` is one of the live keys above.
            let name = copy_text(unsafe { xbps::xbps_dictionary_keysym_cstring_nocopy(key) })?;
            // SAFETY: both objects are live.
            let value = unsafe { xbps::xbps_dictionary_get_keysym(dictionary, key) };
            Some((name, Self::share(value)?))
        };
        keys.iter().filter_map(entry).collect()
    }

    #[must_use]
    pub fn flag(&self, key: &CStr) -> Option<bool> {
        let mut value = false;
        let dictionary = self.raw.as_ptr().cast();
        // SAFETY: the object is live, and `value` is writable.
        unsafe { xbps::xbps_dictionary_get_bool(dictionary, key.as_ptr(), &raw mut value) }
            .then_some(value)
    }

    #[must_use]
    pub fn number(&self, key: &CStr) -> Option<u64> {
        let mut value = 0;
        let dictionary = self.raw.as_ptr().cast();
        // SAFETY: the object is live, and `value` is writable.
        unsafe { xbps::xbps_dictionary_get_uint64(dictionary, key.as_ptr(), &raw mut value) }
            .then_some(value)
    }
}

impl Drop for Object<'_> {
    fn drop(&mut self) {
        // SAFETY: gives back the one reference this value holds.
        unsafe { xbps::xbps_object_release(self.raw.as_ptr()) };
    }
}

/// Orders two versions, or two names with versions, as XBPS does.
#[must_use]
pub fn compare_versions(first: &str, second: &str) -> Ordering {
    let first = CString::new(first).unwrap_or_default();
    let second = CString::new(second).unwrap_or_default();
    // SAFETY: both strings are only read.
    unsafe { xbps::xbps_cmpver(first.as_ptr(), second.as_ptr()) }.cmp(&0)
}

/// The name in `name-version_revision`.
#[must_use]
pub fn package_name(package: &str) -> Option<String> {
    name_from(xbps::xbps_pkg_name, package)
}

/// The name in a dependency such as `name>=version`.
#[must_use]
pub fn dependency_name(pattern: &str) -> Option<String> {
    name_from(xbps::xbps_pkgpattern_name, pattern)
}

fn name_from(
    parse: unsafe extern "C" fn(*mut c_char, usize, *const c_char) -> bool,
    text: &str,
) -> Option<String> {
    let text = CString::new(text).ok()?;
    let mut name: [c_char; NAME_SIZE] = [0; NAME_SIZE];
    // SAFETY: `parse` is a libxbps function that writes at most the given size,
    // with the final zero.
    let found = unsafe { parse(name.as_mut_ptr(), name.len(), text.as_ptr()) };
    found.then(|| copy_text(name.as_ptr())).flatten()
}

unsafe extern "C" fn add_repository(
    repository: *mut xbps::xbps_repo,
    list: *mut c_void,
    _done: *mut bool,
) -> c_int {
    // SAFETY: libxbps passes a live repository.
    let Some(repository) = (unsafe { repository.as_ref() }) else {
        return 0;
    };
    // SAFETY: `Handle::repositories` passes this list and does not use it now.
    let list = unsafe { &mut *list.cast::<Vec<Repository<'_>>>() };
    if let Some(packages) = Object::share(repository.idx.cast()) {
        let uri = copy_text(repository.uri).unwrap_or_default();
        list.push(Repository { uri, packages });
    }
    0
}

unsafe extern "C" fn add_package(
    _handle: *mut xbps::xbps_handle,
    package: *mut c_void,
    _name: *const c_char,
    list: *mut c_void,
    _done: *mut bool,
) -> c_int {
    // SAFETY: `Handle::installed` passes this list and does not use it now.
    let list = unsafe { &mut *list.cast::<Vec<Object<'_>>>() };
    list.extend(Object::share(package));
    0
}

fn copy_text(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: callers pass a string that libxbps ended with a zero.
    let text = unsafe { CStr::from_ptr(text) };
    Some(text.to_string_lossy().into_owned())
}

fn copy_path(target: &mut [c_char], path: &Path) -> io::Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let path = path.as_bytes_with_nul();
    let target = target
        .get_mut(..path.len())
        .ok_or(io::ErrorKind::InvalidFilename)?;
    for (to, from) in target.iter_mut().zip(path) {
        *to = c_char::from_ne_bytes([*from]);
    }
    Ok(())
}

/// Some libxbps functions return the error number negated.
fn check(code: c_int) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code.saturating_abs())),
    }
}
