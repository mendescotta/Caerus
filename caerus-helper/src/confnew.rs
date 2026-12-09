//! `CONFNEW_ACCEPT` / `CONFNEW_DISCARD`: resolve a pending configuration file
//! (`<base>.new-<version>` on XBPS, `<base>.apk-new` on APK) left next to a
//! file the user modified. Runs as root, so every refusal is strict:
//!
//! - the path is checked purely by `shared/confnew.rs` (absolute, under
//!   `/etc/`, no `..`, control characters or whitespace, a pending file name);
//! - every directory on the way is looked at with `lstat` and refused if it is
//!   a symlink, is not a directory, is not owned by root or is writable by
//!   group/other, so no unprivileged user can swap a component between the
//!   check and the rename. (The helper forbids `unsafe`, so this replaces an
//!   `openat(O_NOFOLLOW)` walk);
//! - the pending file is opened and judged by its descriptor's metadata
//!   (regular, root-owned, not group/world-writable for accept, one link) and
//!   must be the very file `lstat` showed;
//! - the GUI sends the identity (dev, inode, size, mtime, ctime) of the pending file
//!   and of the base it reviewed; anything else is refused, so content that
//!   changed after the review is never installed or deleted.
//!
//! Accepting never leaves the active path missing and never touches the
//! pending file until the end: the old base is preserved as
//! `<base>.caerus-old` by copy (a hard link would bump the base's ctime and
//! hide an in-place edit), the new content is copied into a private same-directory staging file with
//! the final owner and mode, fsynced, and published with one `rename` over
//! the base; only then is the pending file removed. A failure before the
//! publish leaves the base and the pending file exactly as they were.
//!
//! A base (or the mode that would be applied) with group/world write bits is
//! refused: POSIX ACLs and xattrs cannot be read or copied without `unsafe`,
//! and a mode copied onto a fresh inode would silently widen an ACL'd file.
//! SELinux labels are not preserved either (Void, Alpine and Chimera do not
//! use SELinux by default).
//!
//! Two races are closed after the last check: right before the publish the
//! base is hard-linked to a private name (this bumps its ctime, so ctime is
//! left out of that compare; if the link cannot be made nothing is installed
//! and the base and pending file are left as they were), and after the rename the pinned inode is compared
//! with the reviewed one; if it was edited meanwhile it is kept as
//! `<base>.caerus-displaced` and reported. The pending file is likewise
//! renamed to a private name and verified before it is deleted; a mismatch
//! is never deleted. An atomic replacement of the base made between the pin
//! and the rename cannot be detected without `renameat2(RENAME_EXCHANGE)`,
//! which std does not expose (and the helper may not use libc or `unsafe`), so
//! concurrent root writers during the operation are out of scope.
//!
//! The reviewed identities are re-checked after the copy, right before the
//! publish and right before the pending file is deleted, and the previous
//! `.caerus-old` is only replaced once the publish has succeeded.
//!
//! The root and the trusted owners are parameters so tests can run on a
//! temporary directory.
use crate::confnew_names::{validate_pending_path, Flavor, Identity};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where paths resolve and which uids are trusted to own what.
pub struct Environment {
    root: PathBuf,
    /// Owner required of every directory on the way.
    dir_uid: u32,
    /// Owner required of the pending file.
    file_uid: u32,
    /// Tests only: make the publishing rename fail.
    #[cfg(test)]
    fail_publish: bool,
    /// Tests only: make the hard link that pins the base fail.
    #[cfg(test)]
    fail_pin: bool,
    /// Tests only: runs at the named step, to change files "concurrently".
    #[cfg(test)]
    hook: Option<Box<dyn Fn(Stage)>>,
}

/// Steps at which tests can interfere.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    AfterBackup,
    AfterStaging,
    BeforePublish,
    /// After the last base check, right before the base is captured and replaced.
    AfterFinalCheck,
    BeforeRemove,
    /// After the pending identity check, right before it is renamed away.
    BeforeCapture,
    /// After the pending entry was renamed to its private name.
    AfterCapture,
    AfterPublish,
}

impl Environment {
    pub fn system() -> Self {
        Self {
            root: PathBuf::from("/"),
            dir_uid: 0,
            file_uid: 0,
            #[cfg(test)]
            fail_publish: false,
            #[cfg(test)]
            fail_pin: false,
            #[cfg(test)]
            hook: None,
        }
    }

    #[cfg(test)]
    fn at(&self, stage: Stage) {
        if let Some(hook) = &self.hook {
            hook(stage);
        }
    }
}

/// A pending file that passed every check.
struct Target {
    pending: PathBuf,
    /// The pending file, opened and verified.
    file: File,
    file_meta: Metadata,
    base: PathBuf,
    base_meta: Option<Metadata>,
}

fn on_disk(env: &Environment, absolute: &str) -> PathBuf {
    env.root.join(absolute.trim_start_matches('/'))
}

/// Refuses a directory that is not a plain directory owned by `owner`
/// and writable only by its owner.
pub(crate) fn check_plain_directory(path: &Path, owner: u32) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{} is a symbolic link", path.display()));
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", path.display()));
    }
    if meta.uid() != owner {
        return Err(format!("{} is not owned by root", path.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by other users", path.display()));
    }
    Ok(())
}

/// Applies [`check_plain_directory`] to every component of the absolute
/// directory `dir`, from just below `root`, so no unprivileged user can
/// redirect or swap any step of the path.
pub(crate) fn check_directory_chain(root: &Path, owner: u32, dir: &str) -> Result<(), String> {
    let mut current = root.to_path_buf();
    for component in dir.split('/').filter(|c| !c.is_empty()) {
        current.push(component);
        check_plain_directory(&current, owner)?;
    }
    Ok(())
}

fn check_directories(env: &Environment, absolute: &str) -> Result<(), String> {
    let (dir, _) = absolute
        .rsplit_once('/')
        .ok_or_else(|| "path must be absolute".to_string())?;
    check_directory_chain(&env.root, env.dir_uid, dir)
}

fn regular_file_meta(path: &Path) -> Result<Option<Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => Ok(Some(meta)),
        Ok(_) => Err(format!("{} is not a regular file", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

const CHANGED: &str = "changed since it was reviewed; refresh the list and review it again";

/// Validates the pending file and (for accept) the base, and compares both
/// with what the GUI reviewed. `for_accept` adds the checks that matter when
/// the content is about to be installed.
fn check_target(
    env: &Environment,
    newpath: &str,
    flavor: Flavor,
    reviewed_pending: &Identity,
    // `None`: its identity is not compared (discard); `Some(x)`: it must be `x`.
    reviewed_base: Option<Option<&Identity>>,
    for_accept: bool,
) -> Result<Target, String> {
    let base_path = validate_pending_path(newpath, flavor).map_err(str::to_string)?;
    check_directories(env, newpath)?;
    let pending = on_disk(env, newpath);
    let listed = regular_file_meta(&pending)?
        .ok_or_else(|| format!("{} does not exist", pending.display()))?;
    let file = File::open(&pending).map_err(|e| format!("{}: {e}", pending.display()))?;
    // Judge the descriptor, not the path.
    let file_meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", pending.display()))?;
    if !file_meta.is_file() || file_meta.dev() != listed.dev() || file_meta.ino() != listed.ino() {
        return Err(format!(
            "{} changed while it was checked",
            pending.display()
        ));
    }
    if file_meta.uid() != env.file_uid {
        return Err(format!("{} is not owned by root", pending.display()));
    }
    if file_meta.nlink() != 1 {
        return Err(format!("{} has several hard links", pending.display()));
    }
    if for_accept && file_meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{} is writable by group or other users",
            pending.display()
        ));
    }
    if Identity::from_metadata(&file_meta) != *reviewed_pending {
        return Err(format!("{} {CHANGED}", pending.display()));
    }
    let base = on_disk(env, &base_path);
    // An existing base must be a regular file even when it is not replaced.
    let base_meta = regular_file_meta(&base)?;
    if let Some(reviewed_base) = reviewed_base {
        let current_base = base_meta.as_ref().map(Identity::from_metadata);
        if current_base.as_ref() != reviewed_base {
            return Err(format!("{} {CHANGED}", base.display()));
        }
    }
    Ok(Target {
        pending,
        file,
        file_meta,
        base,
        base_meta,
    })
}

fn sibling(path: &Path, tag: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    path.with_file_name(format!(
        ".{name}.caerus-{tag}-{}-{nanos:x}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

fn old_copy(base: &Path) -> PathBuf {
    let mut name = base.as_os_str().to_owned();
    name.push(".caerus-old");
    PathBuf::from(name)
}

/// Removes a temporary file unless it was published.
struct Temp(Option<PathBuf>);

impl Temp {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Creates a new private file at `path`, fills it from `source`, then gives
/// it the final owner and mode and flushes it to disk.
fn write_staging(
    path: &Path,
    source: &mut File,
    owner: (u32, u32),
    mode: u32,
) -> Result<(), String> {
    let describe = |what: &str, e: io::Error| format!("{what} {}: {e}", path.display());
    let mut staging = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| describe("cannot create", e))?;
    io::copy(source, &mut staging).map_err(|e| describe("cannot write", e))?;
    fchown(&staging, Some(owner.0), Some(owner.1))
        .map_err(|e| describe("cannot set owner of", e))?;
    staging
        .set_permissions(fs::Permissions::from_mode(mode & 0o7777))
        .map_err(|e| describe("cannot set mode of", e))?;
    staging.flush().map_err(|e| describe("cannot write", e))?;
    staging.sync_all().map_err(|e| describe("cannot sync", e))
}

/// A backup of the base under a temporary name; it only becomes
/// `<base>.caerus-old` once the new file is published.
struct Backup {
    temp: PathBuf,
    guard: Temp,
}

/// Preserves the current base (by copy, which leaves its ctime alone) without moving it.
fn back_up_base(target: &Target, base_meta: &Metadata) -> Result<Backup, String> {
    // Renaming over a symlink would replace it, but over a directory it fails.
    regular_file_meta(&old_copy(&target.base))?;
    let temp = sibling(&target.base, "bak");
    let guard = Temp(Some(temp.clone()));
    let mut source = File::open(&target.base)
        .map_err(|e| format!("cannot read {}: {e}", target.base.display()))?;
    let opened = source
        .metadata()
        .map_err(|e| format!("{}: {e}", target.base.display()))?;
    if opened.dev() != base_meta.dev() || opened.ino() != base_meta.ino() {
        return Err(format!("{} {CHANGED}", target.base.display()));
    }
    write_staging(
        &temp,
        &mut source,
        (base_meta.uid(), base_meta.gid()),
        base_meta.mode(),
    )?;
    Ok(Backup { temp, guard })
}

/// The pending file must still be the reviewed one, both as the opened
/// descriptor and as what the path points at.
fn pending_unchanged(target: &Target, reviewed: &Identity) -> Result<(), String> {
    let by_descriptor = target
        .file
        .metadata()
        .map_err(|e| format!("{}: {e}", target.pending.display()))?;
    let by_path = fs::symlink_metadata(&target.pending)
        .map_err(|e| format!("{}: {e}", target.pending.display()))?;
    if Identity::from_metadata(&by_descriptor) != *reviewed
        || !by_path.file_type().is_file()
        || Identity::from_metadata(&by_path) != *reviewed
    {
        return Err(format!("{} {CHANGED}", target.pending.display()));
    }
    Ok(())
}

fn base_unchanged(target: &Target, reviewed: Option<&Identity>) -> Result<(), String> {
    let current = regular_file_meta(&target.base)?;
    if current.as_ref().map(Identity::from_metadata).as_ref() != reviewed {
        return Err(format!("{} {CHANGED}", target.base.display()));
    }
    Ok(())
}

/// Same file and content as reviewed, ignoring the ctime that our own
/// rename or hard link just bumped.
fn same_file_and_content(a: &Identity, b: &Identity) -> bool {
    (a.dev, a.ino, a.size, a.mtime_ns) == (b.dev, b.ino, b.size, b.mtime_ns)
}

/// Deletes the pending file if it still has the reviewed identity. The entry
/// is first renamed to a private name so that what gets deleted is the file
/// that was inspected, not whatever replaced it after the path check; a
/// mismatch is never deleted (it is put back if the name is still free).
fn remove_pending(env: &Environment, target: &Target, reviewed: &Identity) -> Result<(), String> {
    #[cfg(test)]
    env.at(Stage::BeforeRemove);
    #[cfg(not(test))]
    let _ = env;
    let current = fs::symlink_metadata(&target.pending)
        .map_err(|e| format!("{}: {e}", target.pending.display()))?;
    if !current.file_type().is_file() || Identity::from_metadata(&current) != *reviewed {
        return Err(format!(
            "{} {CHANGED}; it was left in place",
            target.pending.display()
        ));
    }
    #[cfg(test)]
    env.at(Stage::BeforeCapture);
    let captured = sibling(&target.pending, "del");
    fs::rename(&target.pending, &captured)
        .map_err(|e| format!("cannot remove {}: {e}", target.pending.display()))?;
    #[cfg(test)]
    env.at(Stage::AfterCapture);
    // The rename changes the ctime, so it is not compared here.
    let genuine = fs::symlink_metadata(&captured).is_ok_and(|m| {
        m.file_type().is_file() && same_file_and_content(&Identity::from_metadata(&m), reviewed)
    });
    if genuine {
        return fs::remove_file(&captured)
            .map_err(|e| format!("cannot remove {}: {e}", captured.display()));
    }
    // Put it back only if the original name is still free; hard_link never
    // replaces an existing entry and the temporary name is then dropped.
    let restored =
        fs::hard_link(&captured, &target.pending).is_ok() && fs::remove_file(&captured).is_ok();
    if restored {
        Err(format!(
            "{} {CHANGED}; it was not removed and left in place",
            target.pending.display()
        ))
    } else {
        Err(format!(
            "{} {CHANGED}; it was not removed and is kept as {} for recovery",
            target.pending.display(),
            captured.display()
        ))
    }
}

/// Gives the displaced base a free `<base>.caerus-displaced[.N]` name (a hard
/// link never replaces an existing entry) and drops the private name.
fn keep_displaced(private: &Path, base: &Path) -> io::Result<PathBuf> {
    let mut last = io::Error::other("no free name");
    for n in 0..100 {
        let mut name = base.as_os_str().to_owned();
        name.push(".caerus-displaced");
        if n > 0 {
            name.push(format!(".{n}"));
        }
        let candidate = PathBuf::from(name);
        match fs::hard_link(private, &candidate) {
            Ok(()) => {
                fs::remove_file(private)?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = e,
            Err(e) => return Err(e),
        }
    }
    Err(last)
}

fn pin_base(env: &Environment, base: &Path, link: &Path) -> io::Result<()> {
    #[cfg(test)]
    if env.fail_pin {
        return Err(io::Error::other("injected pin failure"));
    }
    #[cfg(not(test))]
    let _ = env;
    fs::hard_link(base, link)
}

fn publish(env: &Environment, from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    if env.fail_publish {
        return Err(io::Error::other("injected publish failure"));
    }
    #[cfg(not(test))]
    let _ = env;
    fs::rename(from, to)
}

/// Replaces the base with the pending file's content (see the module
/// documentation). Returns a log line.
pub fn accept(
    env: &Environment,
    newpath: &str,
    flavor: Flavor,
    reviewed_pending: &Identity,
    reviewed_base: Option<&Identity>,
) -> Result<String, String> {
    let mut target = check_target(
        env,
        newpath,
        flavor,
        reviewed_pending,
        Some(reviewed_base),
        true,
    )?;
    let (owner, mode) = match &target.base_meta {
        Some(meta) => ((meta.uid(), meta.gid()), meta.mode()),
        None => (
            (target.file_meta.uid(), target.file_meta.gid()),
            target.file_meta.mode(),
        ),
    };
    if mode & 0o022 != 0 {
        return Err(format!(
            "{} has group/world-writable permissions or an ACL; merge it manually",
            target.base.display()
        ));
    }
    let backup = match target.base_meta.clone() {
        Some(base_meta) => Some(back_up_base(&target, &base_meta)?),
        None => None,
    };
    // The copy leaves the base's ctime alone, so the full reviewed identity
    // must still hold once the backup exists.
    #[cfg(test)]
    env.at(Stage::AfterBackup);
    if backup.is_some() {
        base_unchanged(&target, reviewed_base)?;
    }
    let staging = sibling(&target.base, "tmp");
    let mut guard = Temp(Some(staging.clone()));
    write_staging(&staging, &mut target.file, owner, mode)?;
    #[cfg(test)]
    env.at(Stage::AfterStaging);
    // What was copied must still be what was reviewed.
    pending_unchanged(&target, reviewed_pending)?;
    #[cfg(test)]
    env.at(Stage::BeforePublish);
    base_unchanged(&target, reviewed_base)?;
    #[cfg(test)]
    env.at(Stage::AfterFinalCheck);
    // Pin the inode about to be displaced under a private name (a hard link
    // bumps its ctime, which is why that is left out of the later compare).
    // Without the pin an edit made during the install could not be detected,
    // so a failure here refuses to install; `guard` removes the staged file
    // and the backup's guard drops the temporary copy on the way out.
    // An atomic replacement of the base made after the pin and before the
    // rename cannot be detected without renameat2(RENAME_EXCHANGE), which std
    // does not expose, and the helper may not use libc or unsafe. Concurrent
    // root writers during the operation are therefore out of scope.
    let mut pinned = None;
    if backup.is_some() {
        let link = sibling(&target.base, "old");
        match pin_base(env, &target.base, &link) {
            Ok(()) => pinned = Some(Temp(Some(link))),
            Err(e) => {
                return Err(format!(
                    "cannot pin {} before replacing it: {e}; nothing was changed",
                    target.base.display()
                ));
            }
        }
    }
    publish(env, &staging, &target.base)
        .map_err(|e| format!("cannot install {}: {e}", target.base.display()))?;
    guard.disarm();
    #[cfg(test)]
    env.at(Stage::AfterPublish);
    // The new content is live; finish the bookkeeping and report any problem.
    let mut problems = Vec::new();
    if let (Some(mut pin), Some(reviewed)) = (pinned, reviewed_base) {
        let link = pin.0.clone().unwrap_or_default();
        let untouched = fs::symlink_metadata(&link).is_ok_and(|m| {
            m.file_type().is_file() && same_file_and_content(&Identity::from_metadata(&m), reviewed)
        });
        if !untouched {
            // The base was edited after the final check: keep what was displaced.
            match keep_displaced(&link, &target.base) {
                Ok(kept) => {
                    pin.disarm();
                    problems.push(format!(
                        "{} was changed while it was being replaced; the version that was replaced is saved as {}",
                        target.base.display(),
                        kept.display()
                    ));
                }
                Err(e) => {
                    pin.disarm();
                    problems.push(format!(
                        "{} was changed while it was being replaced; the replaced version is kept as {} ({e})",
                        target.base.display(),
                        link.display()
                    ));
                }
            }
        }
    }
    let mut old = None;
    if let Some(mut backup) = backup {
        let old_path = old_copy(&target.base);
        match fs::rename(&backup.temp, &old_path) {
            Ok(()) => {
                backup.guard.disarm();
                old = Some(old_path);
            }
            Err(e) => {
                // The active file is already replaced: this is the only copy
                // of the previous content, so keep it under its private name.
                backup.guard.disarm();
                problems.push(format!(
                    "could not keep the previous file as backup ({e}); it is saved as {}",
                    backup.temp.display()
                ));
            }
        }
    }
    if let Err(e) = remove_pending(env, &target, reviewed_pending) {
        problems.push(e);
    }
    if !problems.is_empty() {
        return Err(format!(
            "installed {}, but {}",
            target.base.display(),
            problems.join("; ")
        ));
    }
    let line = match old {
        Some(old) => format!(
            "installed {} as {}; previous file kept as {}",
            target.pending.display(),
            target.base.display(),
            old.display()
        ),
        None => format!(
            "installed {} as {} (there was no previous file)",
            target.pending.display(),
            target.base.display()
        ),
    };
    Ok(line)
}

/// Deletes the pending file, leaving the current one untouched.
pub fn discard(
    env: &Environment,
    newpath: &str,
    flavor: Flavor,
    reviewed_pending: &Identity,
) -> Result<String, String> {
    // The base is not replaced, but it must still be a regular file (or
    // absent) like for accept; its content is not compared.
    let target = check_target(env, newpath, flavor, reviewed_pending, None, false)?;
    remove_pending(env, &target, reviewed_pending)?;
    Ok(format!("removed {}", target.pending.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "caerus-confnew-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            ));
            fs::create_dir_all(root.join("etc/sub")).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
            for dir in ["etc", "etc/sub"] {
                fs::set_permissions(root.join(dir), fs::Permissions::from_mode(0o755)).unwrap();
            }
            Self { root }
        }

        fn env(&self) -> Environment {
            let uid = fs::metadata(&self.root).unwrap().uid();
            Environment {
                root: self.root.clone(),
                dir_uid: uid,
                file_uid: uid,
                fail_publish: false,
                fail_pin: false,
                hook: None,
            }
        }

        fn path(&self, rel: &str) -> PathBuf {
            self.root.join(rel)
        }

        fn write(&self, rel: &str, text: &str, mode: u32) {
            fs::write(self.path(rel), text).unwrap();
            fs::set_permissions(self.path(rel), fs::Permissions::from_mode(mode)).unwrap();
        }

        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }

        fn id(&self, rel: &str) -> Identity {
            Identity::from_metadata(&fs::symlink_metadata(self.path(rel)).unwrap())
        }

        fn mode(&self, rel: &str) -> u32 {
            fs::metadata(self.path(rel)).unwrap().mode() & 0o7777
        }

        /// Accept with the identities the file has right now.
        fn accept(
            &self,
            env: &Environment,
            new: &str,
            base: Option<&str>,
        ) -> Result<String, String> {
            let rel = new.trim_start_matches('/');
            accept(
                env,
                new,
                Flavor::Xbps,
                &self.id(rel),
                base.map(|b| self.id(b)).as_ref(),
            )
        }

        fn leftovers(&self, dir: &str) -> Vec<String> {
            fs::read_dir(self.path(dir))
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn accepting_publishes_the_new_content_and_keeps_the_old_one_and_its_mode() {
        let fx = Fixture::new("accept");
        fx.write("etc/sub/app.conf", "mine\n", 0o640);
        fx.write("etc/sub/app.conf.new-1.2_3", "theirs\n", 0o644);
        fx.write("etc/sub/app.conf.caerus-old", "older\n", 0o600);
        fx.accept(
            &fx.env(),
            "/etc/sub/app.conf.new-1.2_3",
            Some("etc/sub/app.conf"),
        )
        .unwrap();
        assert_eq!(fx.read("etc/sub/app.conf"), "theirs\n");
        assert_eq!(fx.read("etc/sub/app.conf.caerus-old"), "mine\n");
        assert!(!fx.path("etc/sub/app.conf.new-1.2_3").exists());
        assert_eq!(fx.mode("etc/sub/app.conf"), 0o640);
        assert_eq!(fx.mode("etc/sub/app.conf.caerus-old"), 0o640);
        assert!(
            fx.leftovers("etc/sub").is_empty(),
            "{:?}",
            fx.leftovers("etc/sub")
        );
    }

    #[test]
    fn the_active_path_is_never_missing_and_the_backup_is_a_separate_file() {
        let fx = Fixture::new("present");
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        let before = fx.id("etc/a.conf");
        fx.accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap();
        // The backup is a copy; the base is a new inode published by rename.
        assert_ne!(fx.id("etc/a.conf.caerus-old").ino, before.ino);
        assert_ne!(fx.id("etc/a.conf").ino, before.ino);
        assert_eq!(fx.read("etc/a.conf.caerus-old"), "mine\n");
    }

    #[test]
    fn accepting_without_a_base_installs_the_new_file_with_its_own_mode() {
        let fx = Fixture::new("nobase");
        fx.write("etc/new.conf.new-2_1", "theirs\n", 0o600);
        fx.accept(&fx.env(), "/etc/new.conf.new-2_1", None).unwrap();
        assert_eq!(fx.read("etc/new.conf"), "theirs\n");
        assert_eq!(fx.mode("etc/new.conf"), 0o600);
        assert!(!fx.path("etc/new.conf.caerus-old").exists());
        assert!(!fx.path("etc/new.conf.new-2_1").exists());
    }

    #[test]
    fn a_failed_publish_leaves_base_pending_and_previous_backup_intact() {
        let fx = Fixture::new("inject");
        fx.write("etc/a.conf", "mine\n", 0o600);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        fx.write("etc/a.conf.caerus-old", "older\n", 0o600);
        let ids = [
            fx.id("etc/a.conf"),
            fx.id("etc/a.conf.new-1_1"),
            fx.id("etc/a.conf.caerus-old"),
        ];
        {
            let mut env = fx.env();
            env.fail_publish = true;
            let err = fx
                .accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
                .unwrap_err();
            assert!(err.contains("injected"), "{err}");
            assert_eq!(fx.read("etc/a.conf"), "mine\n");
            assert_eq!(fx.read("etc/a.conf.new-1_1"), "theirs\n");
            assert_eq!(fx.read("etc/a.conf.caerus-old"), "older\n");
            // The pending file was never chmod'ed or chown'ed (it is only read).
            assert_eq!(fx.mode("etc/a.conf.new-1_1"), 0o644);
            assert_eq!(fx.mode("etc/a.conf"), 0o600);
            // The base is the same file; only its ctime moved (the pin link
            // made just before the failed rename), so a retry needs a re-review.
            assert!(same_file_and_content(&fx.id("etc/a.conf"), &ids[0]));
            assert_eq!(fx.id("etc/a.conf.new-1_1"), ids[1]);
            assert_eq!(fx.id("etc/a.conf.caerus-old"), ids[2]);
            // No staging or temporary backup file is left behind.
            assert_eq!(fx.leftovers("etc"), Vec::<String>::new());
        }
    }

    #[test]
    fn a_failed_pin_refuses_to_install_and_changes_nothing() {
        let fx = Fixture::new("pinfail");
        fx.write("etc/a.conf", "mine\n", 0o600);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        fx.write("etc/a.conf.caerus-old", "older\n", 0o600);
        let ids = [
            fx.id("etc/a.conf"),
            fx.id("etc/a.conf.new-1_1"),
            fx.id("etc/a.conf.caerus-old"),
        ];
        let mut env = fx.env();
        env.fail_pin = true;
        let err = fx
            .accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap_err();
        assert!(
            err.contains("cannot pin") && err.contains("nothing was changed"),
            "{err}"
        );
        assert_eq!(fx.read("etc/a.conf"), "mine\n");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "theirs\n");
        assert_eq!(fx.read("etc/a.conf.caerus-old"), "older\n");
        // No link was made, so even the ctime-sensitive identity is unchanged.
        assert_eq!(fx.id("etc/a.conf"), ids[0]);
        assert_eq!(fx.id("etc/a.conf.new-1_1"), ids[1]);
        assert_eq!(fx.id("etc/a.conf.caerus-old"), ids[2]);
        assert_eq!(fx.leftovers("etc"), Vec::<String>::new());
    }

    #[test]
    fn write_permissions_for_group_or_other_on_the_base_are_refused() {
        let fx = Fixture::new("acl");
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        for mode in [0o660, 0o646, 0o666, 0o620] {
            fx.write("etc/a.conf", "mine\n", mode);
            let err = fx
                .accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
                .unwrap_err();
            assert!(err.contains("ACL; merge it manually"), "{mode:o}: {err}");
            assert_eq!(fx.read("etc/a.conf"), "mine\n");
            assert_eq!(fx.mode("etc/a.conf"), mode);
            assert!(fx.path("etc/a.conf.new-1_1").exists());
            assert!(!fx.path("etc/a.conf.caerus-old").exists());
            assert!(fx.leftovers("etc").is_empty());
        }
        // Read-only for others is fine.
        fx.write("etc/a.conf", "mine\n", 0o640);
        fx.accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap();
        assert_eq!(fx.read("etc/a.conf"), "theirs\n");
    }

    /// Runs `accept` with `change` applied at `stage`; returns its result.
    fn accept_with_change(
        fx: &Fixture,
        stage: Stage,
        change: impl Fn() + 'static,
    ) -> Result<String, String> {
        let mut env = fx.env();
        env.hook = Some(Box::new(move |at| {
            if at == stage {
                change();
            }
        }));
        fx.accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
    }

    fn race_fixture(name: &str) -> Fixture {
        let fx = Fixture::new(name);
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        fx
    }

    #[test]
    fn a_pending_file_rewritten_during_the_copy_is_not_installed() {
        let fx = race_fixture("race-copy");
        let pending = fx.path("etc/a.conf.new-1_1");
        let result = accept_with_change(&fx, Stage::AfterStaging, move || {
            let mut file = OpenOptions::new().append(true).open(&pending).unwrap();
            file.write_all(b"unreviewed\n").unwrap();
        });
        assert!(result
            .unwrap_err()
            .contains("changed since it was reviewed"));
        assert_eq!(fx.read("etc/a.conf"), "mine\n");
        // The update that arrived meanwhile is not deleted.
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "theirs\nunreviewed\n");
        assert!(!fx.path("etc/a.conf.caerus-old").exists());
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn a_base_rewritten_in_place_with_the_same_size_and_mtime_is_refused() {
        let fx = race_fixture("same-mtime");
        let base = fx.path("etc/a.conf");
        let reviewed = fx.id("etc/a.conf");
        let mtime = fs::metadata(&base).unwrap().modified().unwrap();
        let mut file = OpenOptions::new().write(true).open(&base).unwrap();
        file.write_all(b"MINE\n").unwrap();
        file.set_modified(mtime).unwrap();
        drop(file);
        let current = fx.id("etc/a.conf");
        assert_eq!(
            (current.size, current.mtime_ns),
            (reviewed.size, reviewed.mtime_ns)
        );
        let err = accept(
            &fx.env(),
            "/etc/a.conf.new-1_1",
            Flavor::Xbps,
            &fx.id("etc/a.conf.new-1_1"),
            Some(&reviewed),
        )
        .unwrap_err();
        assert!(err.contains("changed since it was reviewed"), "{err}");
        assert_eq!(fx.read("etc/a.conf"), "MINE\n");
    }

    #[test]
    fn an_unchanged_base_passes_with_its_full_identity_after_the_backup_copy() {
        let fx = race_fixture("ctime-copy");
        let before = fx.id("etc/a.conf");
        let seen = std::rc::Rc::new(std::cell::Cell::new(None));
        let mut env = fx.env();
        let (base, probe) = (fx.path("etc/a.conf"), seen.clone());
        env.hook = Some(Box::new(move |at| {
            if at == Stage::AfterBackup {
                probe.set(Some(Identity::from_metadata(
                    &fs::symlink_metadata(&base).unwrap(),
                )));
            }
        }));
        fx.accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap();
        assert_eq!(seen.get(), Some(before));
        assert_eq!(fx.read("etc/a.conf"), "theirs\n");
        assert_eq!(fx.read("etc/a.conf.caerus-old"), "mine\n");
    }

    #[test]
    fn a_same_size_same_mtime_edit_during_the_backup_interval_is_refused() {
        let fx = race_fixture("race-backup");
        let base = fx.path("etc/a.conf");
        let mtime = fs::metadata(&base).unwrap().modified().unwrap();
        let result = accept_with_change(&fx, Stage::AfterBackup, move || {
            let mut file = OpenOptions::new().write(true).open(&base).unwrap();
            file.write_all(b"MINE\n").unwrap();
            file.set_modified(mtime).unwrap();
        });
        assert!(result
            .unwrap_err()
            .contains("changed since it was reviewed"));
        assert_eq!(fx.read("etc/a.conf"), "MINE\n");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "theirs\n");
        assert!(!fx.path("etc/a.conf.caerus-old").exists());
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn a_failed_backup_rename_keeps_the_saved_base() {
        let fx = race_fixture("backup-rename");
        let old = fx.path("etc/a.conf.caerus-old");
        let err = accept_with_change(&fx, Stage::AfterPublish, move || {
            fs::create_dir(&old).unwrap();
        })
        .unwrap_err();
        assert!(err.contains("installed"), "{err}");
        assert!(err.contains("it is saved as"), "{err}");
        assert_eq!(fx.read("etc/a.conf"), "theirs\n");
        let kept = fx.leftovers("etc");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fx.read(&format!("etc/{}", kept[0])), "mine\n");
    }

    #[test]
    fn a_base_edited_before_the_publish_is_not_overwritten() {
        let fx = race_fixture("race-base");
        let base = fx.path("etc/a.conf");
        let result = accept_with_change(&fx, Stage::BeforePublish, move || {
            fs::write(&base, "edited just now\n").unwrap();
        });
        assert!(result.unwrap_err().contains("a.conf"));
        assert_eq!(fx.read("etc/a.conf"), "edited just now\n");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "theirs\n");
        assert!(!fx.path("etc/a.conf.caerus-old").exists());
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn a_base_edited_between_the_final_check_and_the_rename_is_kept() {
        let fx = race_fixture("race-displaced");
        let base = fx.path("etc/a.conf");
        let result = accept_with_change(&fx, Stage::AfterFinalCheck, move || {
            fs::write(&base, "edited in the gap, longer\n").unwrap();
        });
        let err = result.unwrap_err();
        assert!(err.contains("caerus-displaced"), "{err}");
        assert_eq!(fx.read("etc/a.conf"), "theirs\n");
        assert_eq!(
            fx.read("etc/a.conf.caerus-displaced"),
            "edited in the gap, longer\n"
        );
        assert_eq!(fx.read("etc/a.conf.caerus-old"), "mine\n");
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn an_unchanged_base_leaves_no_displaced_copy() {
        let fx = race_fixture("no-displaced");
        fx.accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap();
        assert!(!fx.path("etc/a.conf.caerus-displaced").exists());
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn a_pending_file_replaced_after_the_check_is_never_deleted() {
        let fx = race_fixture("race-capture");
        let pending = fx.path("etc/a.conf.new-1_1");
        let result = accept_with_change(&fx, Stage::BeforeCapture, move || {
            fs::remove_file(&pending).unwrap();
            fs::write(&pending, "a newer update\n").unwrap();
            fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
        });
        let err = result.unwrap_err();
        assert!(err.contains("left in place"), "{err}");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "a newer update\n");
        assert!(fx.leftovers("etc").is_empty());
    }

    #[test]
    fn a_replacement_that_cannot_be_put_back_is_kept_under_a_named_path() {
        let fx = race_fixture("race-capture-busy");
        let pending = fx.path("etc/a.conf.new-1_1");
        let result = accept_with_change(&fx, Stage::BeforeCapture, {
            let pending = pending.clone();
            move || {
                fs::remove_file(&pending).unwrap();
                fs::write(&pending, "a newer update\n").unwrap();
                fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
            }
        });
        assert!(result.is_err());
        // Same again, but the name is taken right after the capture.
        let fx = race_fixture("race-capture-busy2");
        let pending = fx.path("etc/a.conf.new-1_1");
        let mut env = fx.env();
        env.hook = Some(Box::new(move |at| match at {
            Stage::BeforeCapture => {
                fs::remove_file(&pending).unwrap();
                fs::write(&pending, "a newer update\n").unwrap();
                fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
            }
            Stage::AfterCapture => fs::write(&pending, "squatter\n").unwrap(),
            _ => {}
        }));
        let err = fx
            .accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap_err();
        assert!(
            err.contains("kept as") && err.contains("for recovery"),
            "{err}"
        );
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "squatter\n");
        let kept = fx.leftovers("etc");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(fx.read(&format!("etc/{}", kept[0])), "a newer update\n");
    }

    #[test]
    fn discarding_a_pending_file_replaced_after_the_check_is_never_deleted() {
        let fx = race_fixture("race-discard-capture");
        let pending = fx.path("etc/a.conf.new-1_1");
        let mut env = fx.env();
        env.hook = Some(Box::new(move |at| {
            if at == Stage::BeforeCapture {
                fs::remove_file(&pending).unwrap();
                fs::write(&pending, "a newer update\n").unwrap();
                fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
            }
        }));
        let id = fx.id("etc/a.conf.new-1_1");
        let err = discard(&env, "/etc/a.conf.new-1_1", Flavor::Xbps, &id).unwrap_err();
        assert!(err.contains("left in place"), "{err}");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "a newer update\n");
    }

    #[test]
    fn a_pending_file_replaced_before_cleanup_is_left_in_place() {
        let fx = race_fixture("race-cleanup");
        let pending = fx.path("etc/a.conf.new-1_1");
        let result = accept_with_change(&fx, Stage::BeforeRemove, move || {
            fs::remove_file(&pending).unwrap();
            fs::write(&pending, "a newer update\n").unwrap();
            fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
        });
        let err = result.unwrap_err();
        assert!(err.contains("left in place"), "{err}");
        // The reviewed content was installed; the newer update survives.
        assert_eq!(fx.read("etc/a.conf"), "theirs\n");
        assert_eq!(fx.read("etc/a.conf.caerus-old"), "mine\n");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "a newer update\n");
    }

    #[test]
    fn discarding_a_pending_file_replaced_meanwhile_leaves_it_in_place() {
        let fx = race_fixture("race-discard");
        let pending = fx.path("etc/a.conf.new-1_1");
        let mut env = fx.env();
        env.hook = Some(Box::new(move |at| {
            if at == Stage::BeforeRemove {
                fs::remove_file(&pending).unwrap();
                fs::write(&pending, "a newer update\n").unwrap();
                fs::set_permissions(&pending, fs::Permissions::from_mode(0o644)).unwrap();
            }
        }));
        let id = fx.id("etc/a.conf.new-1_1");
        let err = discard(&env, "/etc/a.conf.new-1_1", Flavor::Xbps, &id).unwrap_err();
        assert!(err.contains("left in place"), "{err}");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "a newer update\n");
    }

    #[test]
    fn a_failure_in_a_read_only_directory_changes_nothing() {
        let fx = Fixture::new("readonly");
        fx.write("etc/sub/a.conf", "mine\n", 0o600);
        fx.write("etc/sub/a.conf.new-1_1", "theirs\n", 0o644);
        let (base_id, new_id) = (fx.id("etc/sub/a.conf"), fx.id("etc/sub/a.conf.new-1_1"));
        fs::set_permissions(fx.path("etc/sub"), fs::Permissions::from_mode(0o555)).unwrap();
        let result = fx.accept(&fx.env(), "/etc/sub/a.conf.new-1_1", Some("etc/sub/a.conf"));
        fs::set_permissions(fx.path("etc/sub"), fs::Permissions::from_mode(0o755)).unwrap();
        if result.is_ok() {
            return; // root ignores directory modes
        }
        assert_eq!(fx.read("etc/sub/a.conf"), "mine\n");
        assert_eq!(fx.read("etc/sub/a.conf.new-1_1"), "theirs\n");
        assert_eq!(fx.id("etc/sub/a.conf"), base_id);
        assert_eq!(fx.id("etc/sub/a.conf.new-1_1"), new_id);
        assert_eq!(fx.mode("etc/sub/a.conf.new-1_1"), 0o644);
    }

    #[test]
    fn discarding_removes_only_the_pending_file() {
        let fx = Fixture::new("discard");
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        discard(
            &fx.env(),
            "/etc/a.conf.new-1_1",
            Flavor::Xbps,
            &fx.id("etc/a.conf.new-1_1"),
        )
        .unwrap();
        assert!(!fx.path("etc/a.conf.new-1_1").exists());
        assert_eq!(fx.read("etc/a.conf"), "mine\n");
    }

    #[test]
    fn discarding_is_refused_when_the_base_is_a_symlink_or_directory() {
        let fx = Fixture::new("discard-link");
        fx.write("etc/target", "t\n", 0o644);
        symlink("target", fx.path("etc/a.conf")).unwrap();
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        let id = fx.id("etc/a.conf.new-1_1");
        assert!(discard(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id).is_err());
        assert!(fx.path("etc/a.conf.new-1_1").exists());
        fs::remove_file(fx.path("etc/a.conf")).unwrap();
        fs::create_dir(fx.path("etc/a.conf")).unwrap();
        assert!(discard(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id).is_err());
        assert!(fx.path("etc/a.conf.new-1_1").exists());
        fs::remove_dir(fx.path("etc/a.conf")).unwrap();
        discard(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id).unwrap();
    }

    #[test]
    fn refuses_a_pending_symlink() {
        let fx = Fixture::new("symlink-new");
        fx.write("etc/secret", "x\n", 0o600);
        symlink("secret", fx.path("etc/a.conf.new-1_1")).unwrap();
        let id = fx.id("etc/a.conf.new-1_1");
        assert!(accept(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id, None).is_err());
        assert!(discard(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id).is_err());
        assert_eq!(fx.read("etc/secret"), "x\n");
    }

    #[test]
    fn refuses_a_symlinked_base_or_backup() {
        let fx = Fixture::new("symlink-base");
        fx.write("etc/target", "t\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        symlink("target", fx.path("etc/a.conf")).unwrap();
        let id = fx.id("etc/a.conf.new-1_1");
        assert!(accept(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id, None).is_err());
        fs::remove_file(fx.path("etc/a.conf")).unwrap();
        fx.write("etc/a.conf", "mine\n", 0o644);
        symlink("target", fx.path("etc/a.conf.caerus-old")).unwrap();
        assert!(fx
            .accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .is_err());
        assert_eq!(fx.read("etc/target"), "t\n");
        assert_eq!(fx.read("etc/a.conf"), "mine\n");
        assert!(fx.path("etc/a.conf.new-1_1").exists());
    }

    #[test]
    fn refuses_a_symlinked_or_unsafe_directory() {
        let fx = Fixture::new("dirs");
        fs::create_dir(fx.path("elsewhere")).unwrap();
        fs::set_permissions(fx.path("elsewhere"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(fx.path("elsewhere/a.conf.new-1_1"), "x").unwrap();
        symlink("../elsewhere", fx.path("etc/link")).unwrap();
        let id = fx.id("elsewhere/a.conf.new-1_1");
        assert!(discard(&fx.env(), "/etc/link/a.conf.new-1_1", Flavor::Xbps, &id).is_err());
        assert!(fx.path("elsewhere/a.conf.new-1_1").exists());

        fx.write("etc/sub/b.conf.new-1_1", "x", 0o644);
        let id = fx.id("etc/sub/b.conf.new-1_1");
        fs::set_permissions(fx.path("etc/sub"), fs::Permissions::from_mode(0o775)).unwrap();
        assert!(discard(&fx.env(), "/etc/sub/b.conf.new-1_1", Flavor::Xbps, &id).is_err());
        assert!(fx.path("etc/sub/b.conf.new-1_1").exists());
    }

    #[test]
    fn file_level_ownership_and_writability_are_checked_on_the_descriptor() {
        let fx = Fixture::new("filechecks");
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        // Directories pass; the file's owner is not the trusted one.
        let mut env = fx.env();
        env.file_uid += 1;
        let err = fx
            .accept(&env, "/etc/a.conf.new-1_1", Some("etc/a.conf"))
            .unwrap_err();
        assert!(err.contains("not owned by root"), "{err}");
        assert!(
            !err.contains("/etc/ is") && !err.contains("directory"),
            "{err}"
        );
        let id = fx.id("etc/a.conf.new-1_1");
        assert!(discard(&env, "/etc/a.conf.new-1_1", Flavor::Xbps, &id).is_err());

        // Group- or world-writable sources are refused for accept only.
        for mode in [0o664, 0o646, 0o666] {
            fs::set_permissions(
                fx.path("etc/a.conf.new-1_1"),
                fs::Permissions::from_mode(mode),
            )
            .unwrap();
            let err = fx
                .accept(&fx.env(), "/etc/a.conf.new-1_1", Some("etc/a.conf"))
                .unwrap_err();
            assert!(
                err.contains("writable by group or other"),
                "{mode:o}: {err}"
            );
            assert_eq!(fx.read("etc/a.conf"), "mine\n");
            assert!(fx.path("etc/a.conf.new-1_1").exists());
        }
        fs::set_permissions(
            fx.path("etc/a.conf.new-1_1"),
            fs::Permissions::from_mode(0o666),
        )
        .unwrap();
        discard(
            &fx.env(),
            "/etc/a.conf.new-1_1",
            Flavor::Xbps,
            &fx.id("etc/a.conf.new-1_1"),
        )
        .unwrap();
    }

    #[test]
    fn refuses_hard_links_directories_missing_files_and_bad_names() {
        let fx = Fixture::new("misc");
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        fs::hard_link(fx.path("etc/a.conf.new-1_1"), fx.path("etc/linked")).unwrap();
        let id = fx.id("etc/a.conf.new-1_1");
        assert!(discard(&fx.env(), "/etc/a.conf.new-1_1", Flavor::Xbps, &id).is_err());
        fs::remove_file(fx.path("etc/linked")).unwrap();

        for bad in [
            "/etc/a.conf",
            "/etc/a.conf.new-1_1/../a.conf.new-1_1",
            "/etc/a.conf.apk-new",
            "/tmp/a.conf.new-1_1",
            "/etc/a.conf.new-1_1\t",
        ] {
            assert!(discard(&fx.env(), bad, Flavor::Xbps, &id).is_err(), "{bad}");
        }
        assert!(fx.path("etc/a.conf.new-1_1").exists());
        fs::create_dir(fx.path("etc/d.new-1_1")).unwrap();
        assert!(discard(&fx.env(), "/etc/d.new-1_1", Flavor::Xbps, &id).is_err());
        assert!(discard(&fx.env(), "/etc/none.new-1_1", Flavor::Xbps, &id).is_err());
    }

    #[test]
    fn content_changed_after_review_is_refused() {
        let fx = Fixture::new("stale");
        fx.write("etc/a.conf", "mine\n", 0o644);
        fx.write("etc/a.conf.new-1_1", "theirs\n", 0o644);
        let (base_id, new_id) = (fx.id("etc/a.conf"), fx.id("etc/a.conf.new-1_1"));
        let env = fx.env();
        let run = |new: &Identity, base: Option<&Identity>| {
            accept(&env, "/etc/a.conf.new-1_1", Flavor::Xbps, new, base)
        };

        // The same size, replaced by a new inode (APK rewrote it).
        fs::remove_file(fx.path("etc/a.conf.new-1_1")).unwrap();
        fx.write("etc/a.conf.new-1_1", "THEIRS\n", 0o644);
        let err = run(&new_id, Some(&base_id)).unwrap_err();
        assert!(err.contains("changed since it was reviewed"), "{err}");
        assert!(discard(&env, "/etc/a.conf.new-1_1", Flavor::Xbps, &new_id)
            .unwrap_err()
            .contains("changed since it was reviewed"));
        assert_eq!(fx.read("etc/a.conf"), "mine\n");
        assert_eq!(fx.read("etc/a.conf.new-1_1"), "THEIRS\n");

        // Rewritten in place with a different size.
        let new_id = fx.id("etc/a.conf.new-1_1");
        fx.write("etc/a.conf.new-1_1", "longer content\n", 0o644);
        assert!(run(&new_id, Some(&base_id)).is_err());
        let new_id = fx.id("etc/a.conf.new-1_1");

        // The base changed, appeared or disappeared.
        fx.write("etc/a.conf", "edited meanwhile\n", 0o644);
        let err = run(&new_id, Some(&base_id)).unwrap_err();
        assert!(err.contains("a.conf"), "{err}");
        assert!(run(&new_id, None).is_err());
        fs::remove_file(fx.path("etc/a.conf")).unwrap();
        assert!(run(&new_id, Some(&base_id)).is_err());
        assert!(!fx.path("etc/a.conf").exists());
        assert!(fx.path("etc/a.conf.new-1_1").exists());

        // Finally the matching identities work.
        run(&new_id, None).unwrap();
        assert_eq!(fx.read("etc/a.conf"), "longer content\n");
    }
}
