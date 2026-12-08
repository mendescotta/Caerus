//! APK repository management: a Caerus-owned repository list and signing keys.
//!
//! APK has no "add repository" tool, so Caerus owns exactly one file,
//! `/etc/apk/repositories.d/caerus.list` (apk-tools 3 / Alpine 3.23+ and
//! Chimera read `*.list` files from that directory), and only ever touches
//! lines in it. Keys go to `/etc/apk/keys/<name>` and are never replaced.
//!
//! Every directory on the way (`/etc`, `/etc/apk`, `/etc/apk/repositories.d`,
//! `/etc/apk/keys`) must be a real, root-owned directory that nobody else can
//! write to (the same check `CONFNEW_*` uses), verified before anything is
//! opened, locked or written. The lock file and the list must be regular,
//! root-owned, not group/world-writable files, judged by their descriptor.
//!
//! One lock (`/etc/apk/.caerus.lock`) serializes every APK configuration
//! operation from key lookup to publication or rollback.
//!
//! Order of a combined add: validate everything; stage the key and the list
//! (both fsynced); publish the key (hard link); publish the list (rename).
//! Only a failed list publication rolls the key back. A failed directory
//! fsync after a successful publication is a warning, never a rollback.
use super::{has_control_char, stage};
use crate::apk_key::{base64_decode, valid_key_filename, validate_pem, MAX_KEY_BYTES};
use crate::apk_repo_line::{check_url, line as repo_line, parse_line, RepoFormat};
use crate::confnew::{check_directory_chain, check_plain_directory};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const APK_DIR: &str = "/etc/apk";
const REPO_DIR: &str = "/etc/apk/repositories.d";
const KEYS_DIR: &str = "/etc/apk/keys";
const LOCK_FILE: &str = ".caerus.lock";
/// apk-tools 3 loads `etc/apk/keys` and then `lib/apk/keys` (src/context.c,
/// v3.0.0); a same-named file in the first replaces the second, so ours must
/// not differ from it.
const VENDOR_KEY_DIRS: [&str; 1] = ["/lib/apk/keys"];
pub(super) const REPO_FILE: &str = "caerus.list";

const HEADER: &str = "# Managed by Caerus: one repository per line. Edit it from Caerus.\n";

/// Warnings of an operation that succeeded.
pub(super) type Done = Result<Vec<String>, String>;

/// Where tests inject a failure (never set in production).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fail {
    KeyDirSync,
    ListPublish,
    ListDirSync,
}

/// Where paths resolve and which uid must own every directory on the way.
#[derive(Clone)]
pub(super) struct Env {
    root: PathBuf,
    owner: u32,
    #[cfg_attr(not(test), allow(dead_code))]
    fail: Option<Fail>,
}

impl Env {
    pub(super) fn system() -> Self {
        Self {
            root: PathBuf::from("/"),
            owner: 0,
            fail: None,
        }
    }

    fn path(&self, absolute: &str) -> PathBuf {
        self.root.join(absolute.trim_start_matches('/'))
    }

    fn check_chain(&self, absolute_dir: &str) -> Result<(), String> {
        check_directory_chain(&self.root, self.owner, absolute_dir)
    }

    fn injected(&self, point: Fail) -> bool {
        self.fail == Some(point)
    }
}

/// Opens `path` without trusting what is there: not a symlink, and the opened
/// descriptor is a regular, `owner`-owned file nobody else can write, the
/// same file the path still names. `write` also creates it (mode 0600).
/// `Ok(None)` if it does not exist and `write` is false.
fn open_checked(env: &Env, path: &Path, write: bool) -> Result<Option<File>, String> {
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(format!("{} is not a regular file", path.display()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound && !write => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(fail(e)),
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    if write {
        options.write(true).create(true).mode(0o600);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound && !write => return Ok(None),
        Err(e) => return Err(fail(e)),
    };
    let meta = file.metadata().map_err(fail)?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.uid() != env.owner {
        return Err(format!("{} is not owned by root", path.display()));
    }
    if meta.mode() & 0o022 != 0 {
        return Err(format!("{} is writable by other users", path.display()));
    }
    // Still the file the path names (not swapped for a link meanwhile).
    match std::fs::symlink_metadata(path) {
        Ok(now) if now.dev() == meta.dev() && now.ino() == meta.ino() => Ok(Some(file)),
        _ => Err(format!("{} changed while it was opened", path.display())),
    }
}

/// The helper-wide APK configuration lock; held until dropped.
fn lock_config(env: &Env) -> Result<File, String> {
    env.check_chain(APK_DIR)?;
    let path = env.path(APK_DIR).join(LOCK_FILE);
    let file = open_checked(env, &path, true)?
        .ok_or_else(|| format!("{}: could not be created", path.display()))?;
    file.lock()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(file)
}

/// Reads the managed list (`None` if it does not exist) after the file checks.
fn read_list(env: &Env, conf: &Path) -> Result<Option<String>, String> {
    let Some(mut file) = open_checked(env, conf, false)? else {
        return Ok(None);
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("{}: {e}", conf.display()))?;
    Ok(Some(text))
}

/// Syncs `dir` after a publication. A failure is only a warning: the file is
/// already in place and must never be rolled back for it.
fn flush_dir(env: &Env, dir: &Path, point: Fail, warnings: &mut Vec<String>) {
    let result = if env.injected(point) {
        Err(io::Error::other("injected failure"))
    } else {
        File::open(dir).and_then(|d| d.sync_all())
    };
    if let Err(e) = result {
        warnings.push(format!(
            "published, but syncing {} failed: {e}",
            dir.display()
        ));
    }
}

fn check_repo_url(url: &str) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing a repository URL with control characters".to_string());
    }
    check_url(url).map_err(str::to_string)
}

/// `ADDREPO` without a key.
pub(super) fn add_repo(format: RepoFormat, url: &str) -> Done {
    add_repo_with_key(&Env::system(), format, url, None)
}

pub(super) fn remove_repo(format: RepoFormat, url: &str) -> Done {
    remove_repo_in(&Env::system(), format, url)
}

/// What an `/etc/apk/keys` install found.
enum Key {
    /// Already trusted with this exact content (here or by the vendor).
    Present,
    /// Needs publishing.
    New,
}

/// Every check that does not write anything.
fn plan_key(env: &Env, name: &str, content: &[u8]) -> Result<Key, String> {
    if !valid_key_filename(name) {
        return Err("invalid key file name".to_string());
    }
    validate_pem(content).map_err(str::to_string)?;
    env.check_chain(KEYS_DIR)?;
    let dest = env.path(KEYS_DIR).join(name);
    let differs = |path: &Path| {
        format!(
            "{} already exists with different content; it was not replaced",
            path.display()
        )
    };
    // A vendor key of the same name is shadowed by ours: same content only.
    let mut vendor_same = false;
    for dir in VENDOR_KEY_DIRS {
        let path = env.path(dir).join(name);
        match same_content(&path, content, true)? {
            Some(true) => vendor_same = true,
            Some(false) => return Err(differs(&path)),
            None => {}
        }
    }
    match std::fs::symlink_metadata(&dest) {
        Ok(_) => match same_content(&dest, content, false)? {
            Some(true) => Ok(Key::Present),
            _ => Err(differs(&dest)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            Ok(if vendor_same { Key::Present } else { Key::New })
        }
        Err(e) => Err(format!("{}: {e}", dest.display())),
    }
}

/// `None` if `path` does not exist, else whether its content equals `content`.
/// Only regular files qualify; `follow` lets a vendor lookup pass through
/// symlinks (`/lib` is commonly a link to `/usr/lib`), our own key never.
fn same_content(path: &Path, content: &[u8], follow: bool) -> Result<Option<bool>, String> {
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None)
        }
        Err(e) => return Err(fail(e)),
    };
    let meta = if follow && meta.file_type().is_symlink() {
        std::fs::metadata(path).map_err(fail)?
    } else {
        meta
    };
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.len() > MAX_KEY_BYTES as u64 {
        return Ok(Some(false));
    }
    let mut existing = Vec::new();
    File::open(path)
        .and_then(|mut f| f.read_to_end(&mut existing))
        .map_err(fail)?;
    Ok(Some(existing == content))
}

/// A key written (and fsynced) under a temporary name, not yet published.
struct StagedKey {
    tmp: PathBuf,
    dest: PathBuf,
}

impl Drop for StagedKey {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

fn stage_key(env: &Env, name: &str, content: &[u8]) -> Result<StagedKey, String> {
    let dir = env.path(KEYS_DIR);
    let dest = dir.join(name);
    let fail = |e: io::Error| format!("{}: {e}", dest.display());
    let n = super::STAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.caerus-{}-{n}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(fail)?;
    let staged = StagedKey {
        tmp,
        dest: dest.clone(),
    };
    // The process umask must not narrow the mode.
    file.set_permissions(std::fs::Permissions::from_mode(0o644))
        .map_err(fail)?;
    file.write_all(content).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    Ok(staged)
}

impl StagedKey {
    /// Links the key into place; fails instead of replacing or following
    /// anything. `Some(path)` if this call created it.
    fn publish(&self, content: &[u8]) -> Result<Option<PathBuf>, String> {
        match std::fs::hard_link(&self.tmp, &self.dest) {
            Ok(()) => Ok(Some(self.dest.clone())),
            // Installed meanwhile: the same content is fine.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                match same_content(&self.dest, content, false)? {
                    Some(true) => Ok(None),
                    _ => Err(format!(
                        "{} already exists with different content; it was not replaced",
                        self.dest.display()
                    )),
                }
            }
            Err(e) => Err(format!("{}: {e}", self.dest.display())),
        }
    }
}

/// `APK_ADDKEY <filename> <base64>`: both validated here, nothing is a path.
pub(super) fn add_key_command(rest: &str) -> Done {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let [name, encoded] = parts.as_slice() else {
        return Err("expected: APK_ADDKEY <filename> <base64-content>".to_string());
    };
    let content = base64_decode(encoded).ok_or("key content is not valid base64")?;
    add_key_in(&Env::system(), name, &content)
}

pub(super) fn add_key_in(env: &Env, name: &str, content: &[u8]) -> Done {
    // Validate before touching anything, including the lock file.
    if !valid_key_filename(name) {
        return Err("invalid key file name".to_string());
    }
    validate_pem(content).map_err(str::to_string)?;
    let _lock = lock_config(env)?;
    let mut warnings = Vec::new();
    if let Key::New = plan_key(env, name, content)? {
        let staged = stage_key(env, name, content)?;
        staged.publish(content)?;
        flush_dir(env, &env.path(KEYS_DIR), Fail::KeyDirSync, &mut warnings);
    }
    Ok(warnings)
}

/// `APK_ADDREPO <v2|v3> <url> [<filename> <base64>]`.
pub(super) fn add_repo_command(rest: &str) -> Done {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    let (format, url, key) = match parts.as_slice() {
        [format, url] => (format, url, None),
        [format, url, name, encoded] => (format, url, Some((*name, *encoded))),
        _ => {
            return Err(
                "expected: APK_ADDREPO <v2|v3> <url> [<filename> <base64-content>]".to_string(),
            )
        }
    };
    let format = RepoFormat::parse(format).ok_or("repository format must be v2 or v3")?;
    let key = match key {
        Some((name, encoded)) => Some((
            name,
            base64_decode(encoded).ok_or("key content is not valid base64")?,
        )),
        None => None,
    };
    add_repo_with_key(
        &Env::system(),
        format,
        url,
        key.as_ref()
            .map(|(name, content)| (*name, content.as_slice())),
    )
}

/// Creates a directory that is never group/world-writable, not even briefly
/// (the mode is requested at creation, then fixed against a narrowing umask).
fn make_directory(path: &Path) -> Result<(), String> {
    let fail = |e: io::Error| format!("{}: {e}", path.display());
    std::fs::DirBuilder::new()
        .mode(0o755)
        .create(path)
        .map_err(fail)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(fail)
}

/// Adds the repository line and, if given, its signing key as one operation
/// (see the module comment for the order and what is rolled back).
pub(super) fn add_repo_with_key(
    env: &Env,
    format: RepoFormat,
    url: &str,
    key: Option<(&str, &[u8])>,
) -> Done {
    check_repo_url(url)?;
    if let Some((name, content)) = key {
        if !valid_key_filename(name) {
            return Err("invalid key file name".to_string());
        }
        validate_pem(content).map_err(str::to_string)?;
    }
    let _lock = lock_config(env)?;
    let plan = match key {
        Some((name, content)) => Some((name, content, plan_key(env, name, content)?)),
        None => None,
    };
    let dir = env.path(REPO_DIR);
    if std::fs::symlink_metadata(&dir).is_err() {
        make_directory(&dir)?;
    }
    check_plain_directory(&dir, env.owner)?;
    let conf = dir.join(REPO_FILE);
    let existing = read_list(env, &conf)?;
    let present = existing.as_deref().is_some_and(|text| {
        text.lines()
            .any(|l| parse_line(l) == Some((format, url.to_string())))
    });

    // Stage everything (fsynced) before publishing anything.
    let staged_key = match &plan {
        Some((name, content, Key::New)) => Some(stage_key(env, name, content)?),
        _ => None,
    };
    let staged_list = if present {
        None
    } else {
        let mut updated = existing.clone().unwrap_or_else(|| HEADER.to_string());
        if !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&repo_line(format, url));
        updated.push('\n');
        Some(stage(&conf, &updated, existing.is_none())?)
    };

    let mut warnings = Vec::new();
    let created = match (&staged_key, &plan) {
        (Some(staged), Some((_, content, _))) => {
            let created = staged.publish(content)?;
            flush_dir(env, &env.path(KEYS_DIR), Fail::KeyDirSync, &mut warnings);
            created
        }
        _ => None,
    };
    if let Some(staged) = &staged_list {
        if let Err(e) = publish_list(env, staged) {
            // Only a failed list publication takes the key back.
            let Some(key) = created else {
                return Err(e);
            };
            return Err(match std::fs::remove_file(&key) {
                Ok(()) => format!("{e} (the key {} was not kept)", key.display()),
                Err(re) => format!("{e} (the key {} could not be removed: {re})", key.display()),
            });
        }
        flush_dir(env, &dir, Fail::ListDirSync, &mut warnings);
    }
    Ok(warnings)
}

/// The single publication of the list: a rename over the old one, or a hard
/// link (which fails if the file appeared since staging) for a new one.
fn publish_list(env: &Env, staged: &super::Staged) -> Result<(), String> {
    if env.injected(Fail::ListPublish) {
        return Err(format!("{}: injected failure", staged.dest.display()));
    }
    let result = if staged.create_new {
        std::fs::hard_link(&staged.tmp, &staged.dest)
    } else {
        std::fs::rename(&staged.tmp, &staged.dest)
    };
    result.map_err(|e| format!("{}: {e}", staged.dest.display()))
}

/// Removes matching lines from the Caerus-owned list only; a repository that
/// lives in any other file is not Caerus's to change.
pub(super) fn remove_repo_in(env: &Env, format: RepoFormat, url: &str) -> Done {
    check_repo_url(url)?;
    let not_ours =
        || format!("{url} is not in the Caerus-managed {REPO_FILE}; edit its own file by hand");
    let _lock = lock_config(env)?;
    let dir = env.path(REPO_DIR);
    if std::fs::symlink_metadata(&dir).is_err() {
        return Err(not_ours());
    }
    check_plain_directory(&dir, env.owner)?;
    let conf = dir.join(REPO_FILE);
    let contents = read_list(env, &conf)?.ok_or_else(not_ours)?;
    let mut hit = false;
    let mut updated = String::new();
    for line in contents.lines() {
        if parse_line(line) == Some((format, url.to_string())) {
            hit = true;
        } else {
            updated.push_str(line);
            updated.push('\n');
        }
    }
    if !hit {
        return Err(not_ours());
    }
    let staged = stage(&conf, &updated, false)?;
    publish_list(env, &staged)?;
    let mut warnings = Vec::new();
    flush_dir(env, &dir, Fail::ListDirSync, &mut warnings);
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = crate::apk_key::tests::RSA_PEM.as_bytes();
    // A second real key (EC P-256) for "different content".
    const OTHER: &[u8] = crate::apk_key::tests::EC256_PEM.as_bytes();
    const URL: &str = "https://example.org/alpine/main";
    const CHILD: &str = "CAERUS_APK_UMASK_CHILD";

    struct Fx(PathBuf);
    impl Fx {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "caerus-apkrepo-{tag}-{}-{}",
                std::process::id(),
                super::super::STAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&p);
            let fx = Self(p);
            for dir in [
                "etc/apk/repositories.d",
                "etc/apk/keys",
                "lib/apk/keys",
                "usr/share/apk/keys",
            ] {
                std::fs::create_dir_all(fx.0.join(dir)).unwrap();
            }
            for dir in [
                "",
                "etc",
                "etc/apk",
                "etc/apk/repositories.d",
                "etc/apk/keys",
                "lib",
                "lib/apk",
                "lib/apk/keys",
            ] {
                fx.chmod(dir, 0o755);
            }
            fx
        }
        fn env(&self) -> Env {
            Env {
                root: self.0.clone(),
                owner: std::fs::metadata(&self.0).unwrap().uid(),
                fail: None,
            }
        }
        fn failing(&self, point: Fail) -> Env {
            Env {
                fail: Some(point),
                ..self.env()
            }
        }
        fn p(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        fn chmod(&self, rel: &str, mode: u32) {
            std::fs::set_permissions(self.p(rel), std::fs::Permissions::from_mode(mode)).unwrap();
        }
        fn list_path(&self) -> PathBuf {
            self.p("etc/apk/repositories.d").join(REPO_FILE)
        }
        fn list(&self) -> String {
            std::fs::read_to_string(self.list_path()).unwrap()
        }
        fn mode(&self, rel: &str) -> u32 {
            std::fs::metadata(self.p(rel)).unwrap().mode() & 0o7777
        }
    }
    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn add(env: &Env, format: RepoFormat, url: &str) -> Done {
        add_repo_with_key(env, format, url, None)
    }

    #[test]
    fn key_is_written_with_mode_0644_and_no_leftovers() {
        let fx = Fx::new("key");
        add_key_in(&fx.env(), "repo.rsa.pub", KEY).unwrap();
        let path = fx.p("etc/apk/keys/repo.rsa.pub");
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.mode() & 0o7777, 0o644);
        assert_eq!(meta.nlink(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), KEY);
        assert_eq!(entries(&fx.p("etc/apk/keys")), ["repo.rsa.pub"]);
    }

    #[test]
    fn same_key_is_a_noop_and_a_different_one_is_refused() {
        let fx = Fx::new("dup");
        add_key_in(&fx.env(), "a.pub", KEY).unwrap();
        add_key_in(&fx.env(), "a.pub", KEY).unwrap();
        let err = add_key_in(&fx.env(), "a.pub", OTHER).unwrap_err();
        assert!(err.contains("different content"), "{err}");
        assert_eq!(std::fs::read(fx.p("etc/apk/keys/a.pub")).unwrap(), KEY);
        assert_eq!(entries(&fx.p("etc/apk/keys")), ["a.pub"]);
    }

    #[test]
    fn a_key_cannot_shadow_the_vendor_key_apk_reads() {
        // apk-tools 3 reads etc/apk/keys and lib/apk/keys (context.c, v3.0.0).
        let fx = Fx::new("vendor");
        std::fs::write(fx.p("lib/apk/keys/v.rsa.pub"), KEY).unwrap();
        let err = add_key_in(&fx.env(), "v.rsa.pub", OTHER).unwrap_err();
        assert!(err.contains("different content"), "{err}");
        assert!(entries(&fx.p("etc/apk/keys")).is_empty());
        // Identical content: the vendor already trusts it, nothing to do.
        add_key_in(&fx.env(), "v.rsa.pub", KEY).unwrap();
        assert!(entries(&fx.p("etc/apk/keys")).is_empty());
        add_key_in(&fx.env(), "w.rsa.pub", OTHER).unwrap();
        // A key only under /usr/share is not read by apk 3: neither trusted
        // (no no-op) nor a collision.
        std::fs::write(fx.p("usr/share/apk/keys/s.rsa.pub"), KEY).unwrap();
        add_key_in(&fx.env(), "s.rsa.pub", KEY).unwrap();
        assert!(fx.p("etc/apk/keys/s.rsa.pub").exists());
        std::fs::write(fx.p("usr/share/apk/keys/t.rsa.pub"), KEY).unwrap();
        add_key_in(&fx.env(), "t.rsa.pub", OTHER).unwrap();
    }

    #[test]
    fn key_never_follows_or_replaces_symlinks() {
        let fx = Fx::new("link");
        let victim = fx.p("victim");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, fx.p("etc/apk/keys/a.pub")).unwrap();
        assert!(add_key_in(&fx.env(), "a.pub", KEY).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
    }

    #[test]
    fn unsafe_or_redirected_directories_are_refused_before_any_write() {
        // keys dir replaced by a symlink
        let fx = Fx::new("keys-link");
        std::fs::create_dir(fx.p("elsewhere")).unwrap();
        fx.chmod("elsewhere", 0o755);
        std::fs::remove_dir(fx.p("etc/apk/keys")).unwrap();
        std::os::unix::fs::symlink(fx.p("elsewhere"), fx.p("etc/apk/keys")).unwrap();
        assert!(add_key_in(&fx.env(), "a.pub", KEY).is_err());
        assert!(entries(&fx.p("elsewhere")).is_empty());
        // a symlinked parent (/etc/apk)
        let fx = Fx::new("apk-link");
        std::fs::create_dir(fx.p("elsewhere")).unwrap();
        fx.chmod("elsewhere", 0o755);
        std::fs::rename(fx.p("etc/apk"), fx.p("elsewhere/apk")).unwrap();
        std::os::unix::fs::symlink(fx.p("elsewhere/apk"), fx.p("etc/apk")).unwrap();
        assert!(add_key_in(&fx.env(), "a.pub", KEY).is_err());
        assert!(add(&fx.env(), RepoFormat::V2, URL).is_err());
        assert!(remove_repo_in(&fx.env(), RepoFormat::V2, URL).is_err());
        assert!(entries(&fx.p("elsewhere/apk/keys")).is_empty());
        assert!(entries(&fx.p("elsewhere/apk/repositories.d")).is_empty());
        assert!(!fx.p("elsewhere/apk/.caerus.lock").exists());
        // group/world-writable directories at every level
        for dir in ["etc", "etc/apk", "etc/apk/keys", "etc/apk/repositories.d"] {
            let fx = Fx::new("writable");
            fx.chmod(dir, 0o775);
            if dir != "etc/apk/repositories.d" {
                assert!(add_key_in(&fx.env(), "a.pub", KEY).is_err(), "{dir}");
            }
            assert!(
                add_repo_with_key(&fx.env(), RepoFormat::V2, URL, Some(("a.pub", KEY))).is_err(),
                "{dir}"
            );
            assert!(
                remove_repo_in(&fx.env(), RepoFormat::V2, URL).is_err(),
                "{dir}"
            );
            fx.chmod(dir, 0o755);
            assert!(entries(&fx.p("etc/apk/keys")).is_empty(), "{dir}");
            assert!(entries(&fx.p("etc/apk/repositories.d")).is_empty(), "{dir}");
        }
        // a directory owned by somebody else
        let fx = Fx::new("owner");
        let mut env = fx.env();
        env.owner += 1;
        assert!(add_key_in(&env, "a.pub", KEY).is_err());
        assert!(add(&env, RepoFormat::V2, URL).is_err());
    }

    #[test]
    fn repositories_dir_symlink_is_not_followed_or_created_over() {
        let fx = Fx::new("repo-dir-link");
        std::fs::create_dir(fx.p("elsewhere")).unwrap();
        fx.chmod("elsewhere", 0o755);
        std::fs::remove_dir(fx.p("etc/apk/repositories.d")).unwrap();
        std::os::unix::fs::symlink(fx.p("elsewhere"), fx.p("etc/apk/repositories.d")).unwrap();
        assert!(add(&fx.env(), RepoFormat::V2, URL).is_err());
        assert!(remove_repo_in(&fx.env(), RepoFormat::V2, URL).is_err());
        assert!(entries(&fx.p("elsewhere")).is_empty());
    }

    #[test]
    fn the_lock_file_and_list_are_checked_as_files() {
        // A symlinked lock file is refused and its target left alone.
        let fx = Fx::new("lock-link");
        let victim = fx.p("victim");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, fx.p("etc/apk/.caerus.lock")).unwrap();
        for result in [
            add(&fx.env(), RepoFormat::V2, URL),
            remove_repo_in(&fx.env(), RepoFormat::V2, URL),
            add_key_in(&fx.env(), "a.pub", KEY),
        ] {
            assert!(result.is_err());
        }
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        // A group/world-writable lock file is refused too.
        let fx = Fx::new("lock-mode");
        std::fs::write(fx.p("etc/apk/.caerus.lock"), "").unwrap();
        fx.chmod("etc/apk/.caerus.lock", 0o666);
        assert!(add(&fx.env(), RepoFormat::V2, URL).is_err());
        // A lock that is a directory is refused.
        let fx = Fx::new("lock-dir");
        std::fs::create_dir(fx.p("etc/apk/.caerus.lock")).unwrap();
        assert!(add(&fx.env(), RepoFormat::V2, URL).is_err());
        // A symlinked, writable or foreign-owned list is refused untouched.
        let fx = Fx::new("list-link");
        std::fs::write(fx.p("victim"), "keep\n").unwrap();
        std::os::unix::fs::symlink(fx.p("victim"), fx.list_path()).unwrap();
        assert!(add(&fx.env(), RepoFormat::V2, URL).is_err());
        assert!(remove_repo_in(&fx.env(), RepoFormat::V2, URL).is_err());
        assert_eq!(std::fs::read_to_string(fx.p("victim")).unwrap(), "keep\n");
        let fx = Fx::new("list-mode");
        add(&fx.env(), RepoFormat::V2, URL).unwrap();
        fx.chmod("etc/apk/repositories.d/caerus.list", 0o664);
        assert!(add(&fx.env(), RepoFormat::V3, URL).is_err());
        assert!(remove_repo_in(&fx.env(), RepoFormat::V2, URL).is_err());
        fx.chmod("etc/apk/repositories.d/caerus.list", 0o644);
        let mut env = fx.env();
        env.owner += 1; // the file (ours) is now "foreign"; dirs are too, either way refused
        assert!(add(&env, RepoFormat::V3, URL).is_err());
    }

    #[test]
    fn key_rejects_bad_names_pem_and_missing_dir() {
        let fx = Fx::new("bad");
        assert!(add_key_in(&fx.env(), "../a.pub", KEY).is_err());
        assert!(add_key_in(&fx.env(), "a.txt", KEY).is_err());
        assert!(add_key_in(&fx.env(), "a.pub", b"not a key").is_err());
        std::fs::remove_dir(fx.p("etc/apk/keys")).unwrap();
        assert!(add_key_in(&fx.env(), "a.pub", KEY).is_err());
    }

    #[test]
    fn commands_check_their_arguments() {
        assert!(add_key_command("").is_err());
        assert!(add_key_command("a.pub").is_err());
        assert!(add_key_command("a.pub !!!!")
            .unwrap_err()
            .contains("base64"));
        assert!(add_repo_command("").is_err());
        assert!(add_repo_command("v2").is_err());
        assert!(add_repo_command("v9 https://x/y")
            .unwrap_err()
            .contains("v2 or v3"));
        assert!(add_repo_command("v2 https//x/y").is_err());
        assert!(add_repo_command("v2 https://x/y a.pub").is_err());
        assert!(add_repo_command("v2 https://x/y a.pub !!!!")
            .unwrap_err()
            .contains("base64"));
        let err = add_repo_command("v2 https://user:pw@x/y").unwrap_err();
        assert!(err.contains("credentials"), "{err}");
    }

    #[test]
    fn repo_add_creates_owned_file_serializes_formats_and_is_idempotent() {
        let fx = Fx::new("repo");
        let env = fx.env();
        add(&env, RepoFormat::V2, URL).unwrap();
        add(&env, RepoFormat::V3, URL).unwrap();
        add(&env, RepoFormat::V2, URL).unwrap();
        add(&env, RepoFormat::V3, URL).unwrap();
        assert_eq!(fx.list(), format!("{HEADER}v2 {URL}\nv3 {URL}\n"));
        assert_eq!(fx.mode("etc/apk/repositories.d/caerus.list"), 0o644);
    }

    #[test]
    fn bare_lines_are_the_same_repository_as_explicit_v2() {
        let fx = Fx::new("bare");
        let env = fx.env();
        add(&env, RepoFormat::V2, URL).unwrap();
        std::fs::write(fx.list_path(), format!("{HEADER}{URL}\n")).unwrap();
        // Already there as a bare line: no duplicate.
        add(&env, RepoFormat::V2, URL).unwrap();
        assert_eq!(fx.list(), format!("{HEADER}{URL}\n"));
        remove_repo_in(&env, RepoFormat::V2, URL).unwrap();
        assert_eq!(fx.list(), HEADER);
        add(&env, RepoFormat::V2, "https://example.org/x.tar.gz").unwrap();
        assert!(fx.list().ends_with("v2 https://example.org/x.tar.gz\n"));
    }

    #[test]
    fn repo_add_rejects_bad_urls() {
        let fx = Fx::new("repo-bad");
        for url in [
            "",
            "https//example.org/repo",
            "https://",
            "https:///",
            "example.org/x",
            "https://a b",
            "https://a\nset x=y",
            "https://u:p@example.org/x",
        ] {
            assert!(
                add_repo_with_key(&fx.env(), RepoFormat::V2, url, Some(("a.pub", KEY))).is_err(),
                "{url:?}"
            );
        }
        assert!(entries(&fx.p("etc/apk/keys")).is_empty());
        assert!(entries(&fx.p("etc/apk/repositories.d")).is_empty());
    }

    #[test]
    fn key_and_repo_are_one_operation() {
        let fx = Fx::new("both");
        add_repo_with_key(&fx.env(), RepoFormat::V3, URL, Some(("a.pub", KEY))).unwrap();
        assert_eq!(std::fs::read(fx.p("etc/apk/keys/a.pub")).unwrap(), KEY);
        assert_eq!(fx.list(), format!("{HEADER}v3 {URL}\n"));
        // A conflicting key stops the whole thing before the line is written.
        let err = add_repo_with_key(
            &fx.env(),
            RepoFormat::V2,
            "https://x.example/y",
            Some(("a.pub", OTHER)),
        )
        .unwrap_err();
        assert!(err.contains("different content"), "{err}");
        assert_eq!(fx.list(), format!("{HEADER}v3 {URL}\n"));
    }

    #[test]
    fn a_failed_list_publish_takes_back_only_the_key_it_created() {
        let fx = Fx::new("rollback");
        let env = fx.failing(Fail::ListPublish);
        let err = add_repo_with_key(&env, RepoFormat::V2, URL, Some(("n.pub", KEY))).unwrap_err();
        assert!(err.contains("was not kept"), "{err}");
        assert!(entries(&fx.p("etc/apk/keys")).is_empty());
        assert!(!fx.list_path().exists());
        assert_eq!(
            entries(&fx.p("etc/apk/repositories.d")),
            Vec::<String>::new()
        );
        // A key that already existed is not removed by a failing add.
        add_key_in(&fx.env(), "old.pub", KEY).unwrap();
        assert!(add_repo_with_key(&env, RepoFormat::V2, URL, Some(("old.pub", KEY))).is_err());
        assert_eq!(entries(&fx.p("etc/apk/keys")), ["old.pub"]);
        // A failing remove leaves the list as it was.
        add(&fx.env(), RepoFormat::V2, URL).unwrap();
        let before = fx.list();
        assert!(remove_repo_in(&env, RepoFormat::V2, URL).is_err());
        assert_eq!(fx.list(), before);
        assert!(!entries(&fx.p("etc/apk/repositories.d"))
            .iter()
            .any(|n| n.ends_with(".tmp")));
    }

    #[test]
    fn a_directory_sync_failure_is_a_warning_never_a_rollback() {
        for point in [Fail::KeyDirSync, Fail::ListDirSync] {
            let fx = Fx::new("sync");
            let warnings = add_repo_with_key(
                &fx.failing(point),
                RepoFormat::V3,
                URL,
                Some(("a.pub", KEY)),
            )
            .unwrap();
            assert_eq!(warnings.len(), 1, "{point:?}: {warnings:?}");
            assert!(
                warnings[0].starts_with("published, but syncing"),
                "{warnings:?}"
            );
            // Both are in place: never key-only or repo-only.
            assert_eq!(std::fs::read(fx.p("etc/apk/keys/a.pub")).unwrap(), KEY);
            assert_eq!(fx.list(), format!("{HEADER}v3 {URL}\n"));
        }
        // Standalone key and remove too.
        let fx = Fx::new("sync-key");
        let warnings = add_key_in(&fx.failing(Fail::KeyDirSync), "a.pub", KEY).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(fx.p("etc/apk/keys/a.pub").exists());
        add(&fx.env(), RepoFormat::V2, URL).unwrap();
        let warnings = remove_repo_in(&fx.failing(Fail::ListDirSync), RepoFormat::V2, URL).unwrap();
        assert_eq!(warnings.len(), 1);
        assert_eq!(fx.list(), HEADER);
    }

    #[test]
    fn repo_remove_only_touches_the_owned_file_and_matches_the_format() {
        let fx = Fx::new("repo-rm");
        let env = fx.env();
        let other = fx.p("etc/apk/repositories.d/other.list");
        std::fs::write(&other, format!("{URL}\n")).unwrap();
        assert!(remove_repo_in(&env, RepoFormat::V2, URL).is_err());
        add(&env, RepoFormat::V2, URL).unwrap();
        add(&env, RepoFormat::V3, URL).unwrap();
        add(&env, RepoFormat::V2, "https://example.org/extra").unwrap();
        remove_repo_in(&env, RepoFormat::V3, URL).unwrap();
        assert_eq!(
            fx.list(),
            format!("{HEADER}v2 {URL}\nv2 https://example.org/extra\n")
        );
        remove_repo_in(&env, RepoFormat::V2, URL).unwrap();
        assert_eq!(fx.list(), format!("{HEADER}v2 https://example.org/extra\n"));
        assert_eq!(std::fs::read_to_string(&other).unwrap(), format!("{URL}\n"));
        assert!(remove_repo_in(&env, RepoFormat::V2, "https://example.org/nope").is_err());
    }

    #[test]
    fn operations_are_serialized_by_one_lock() {
        let fx = Fx::new("lock");
        let env = fx.env();
        // While the lock is held, none of the four operations makes progress.
        let held = lock_config(&env).unwrap();
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let env = env.clone();
                std::thread::spawn(move || match i {
                    0 => add(&env, RepoFormat::V2, URL),
                    1 => add_key_in(&env, "k.pub", KEY),
                    2 => add_repo_with_key(&env, RepoFormat::V3, URL, Some(("j.pub", OTHER))),
                    _ => remove_repo_in(&env, RepoFormat::V2, URL),
                })
            })
            .collect();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!fx.list_path().exists());
        assert!(entries(&fx.p("etc/apk/keys")).is_empty());
        drop(held);
        let results: Vec<Done> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        // The remove may run before or after the add, but nothing is corrupt.
        assert!(results[..3].iter().all(Result::is_ok), "{results:?}");
        assert!(fx.p("etc/apk/keys/k.pub").exists() && fx.p("etc/apk/keys/j.pub").exists());
        assert!(entries(&fx.p("etc/apk/repositories.d"))
            .iter()
            .all(|n| n == REPO_FILE));
    }

    #[test]
    fn concurrent_adds_lose_no_line() {
        let fx = Fx::new("concurrent");
        let env = fx.env();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let env = env.clone();
                std::thread::spawn(move || {
                    add(
                        &env,
                        RepoFormat::V2,
                        &format!("https://example.org/repo{i}"),
                    )
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let list = fx.list();
        for i in 0..8 {
            assert!(
                list.contains(&format!("v2 https://example.org/repo{i}\n")),
                "{list}"
            );
        }
    }

    /// Runs `test` again in a child process whose umask is `mask`, since the
    /// process umask cannot be changed from safe Rust. In the child it
    /// returns true and the caller runs the checks.
    fn in_umask(mask: &str, test: &str) -> bool {
        if std::env::var_os(CHILD).is_some() {
            return true;
        }
        let exe = std::env::current_exe().unwrap();
        let status = std::process::Command::new("sh")
            .args(["-c", "umask \"$1\"; shift; exec \"$@\""])
            .arg("sh")
            .arg(mask)
            .arg(exe)
            .args(["--exact", test, "--test-threads=1"])
            .env(CHILD, mask)
            .output()
            .unwrap();
        assert!(
            status.status.success(),
            "umask {mask}: {}{}",
            String::from_utf8_lossy(&status.stdout),
            String::from_utf8_lossy(&status.stderr)
        );
        false
    }

    #[test]
    fn modes_are_explicit_under_a_restrictive_or_permissive_umask() {
        const NAME: &str =
            "apk_repo::tests::modes_are_explicit_under_a_restrictive_or_permissive_umask";
        let child = std::env::var(CHILD).ok();
        if child.is_none() {
            for mask in ["077", "000"] {
                assert!(!in_umask(mask, NAME));
            }
            return;
        }
        let fx = Fx::new("umask");
        // repositories.d is missing: it must be created non-writable for others.
        std::fs::remove_dir(fx.p("etc/apk/repositories.d")).unwrap();
        add_repo_with_key(&fx.env(), RepoFormat::V3, URL, Some(("a.pub", KEY))).unwrap();
        assert_eq!(fx.mode("etc/apk/repositories.d"), 0o755);
        assert_eq!(fx.mode("etc/apk/repositories.d/caerus.list"), 0o644);
        assert_eq!(fx.mode("etc/apk/keys/a.pub"), 0o644);
        // Rewriting keeps the list readable too.
        add(&fx.env(), RepoFormat::V2, URL).unwrap();
        remove_repo_in(&fx.env(), RepoFormat::V3, URL).unwrap();
        assert_eq!(fx.mode("etc/apk/repositories.d/caerus.list"), 0o644);
        // The lock file may be private to root.
        assert_eq!(fx.mode("etc/apk/.caerus.lock") & 0o022, 0);
    }
}
