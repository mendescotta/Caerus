#![forbid(unsafe_code)]
mod apk_guard;
#[path = "../../shared/apk_key.rs"]
mod apk_key;
mod apk_repo;
#[allow(dead_code)] // the index matching is for the GUI
#[path = "../../shared/apk_repo.rs"]
mod apk_repo_line;
mod confnew;
#[path = "../../shared/confnew.rs"]
mod confnew_names;
#[path = "../../shared/flatpak_args.rs"]
mod flatpak_args;
#[path = "../../shared/proc_ids.rs"]
mod proc_ids;
#[path = "../../shared/progress.rs"]
mod progress;
mod restarts;
mod reviewed;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

fn assert_root() {
    // Fails closed: unreadable IDs are treated as not root.
    if !matches!(proc_ids::uids(), Some((0, _))) {
        eprintln!("caerus-helper: must run as root");
        std::process::exit(1);
    }
}

/// Longest line relayed; longer ones are cut so one line cannot exhaust memory.
const MAX_LINE_BYTES: usize = 64 * 1024;

/// Calls `f` for every line of `reader` until EOF or `f` returns `false`.
/// Invalid UTF-8 is replaced rather than ending the stream, so a child's
/// final diagnostic is never lost behind one undecodable line.
fn for_each_line_lossy(reader: impl Read, mut f: impl FnMut(String) -> bool) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64);
        match limited.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        // An over-long line continues as the next chunk, which is acceptable.
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if !f(String::from_utf8_lossy(&buf).into_owned()) {
            return;
        }
    }
}

fn run_command(argv: &[&str]) -> Option<i32> {
    let mut child = match Command::new(argv[0])
        .args(&argv[1..])
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("caerus-helper: spawn {}: {}", argv[0], e);
            return None;
        }
    };

    let Some(stdout) = child.stdout.take() else {
        eprintln!("caerus-helper: child stdout was not piped");
        return None;
    };
    let Some(stderr) = child.stderr.take() else {
        eprintln!("caerus-helper: child stderr was not piped");
        return None;
    };

    // Bounded: a chatty child waits for the relay instead of growing memory.
    let (tx, rx) = mpsc::sync_channel::<String>(4096);

    let tx_out = tx.clone();
    let out_handle = thread::spawn(move || {
        for_each_line_lossy(stdout, |line| tx_out.send(line).is_ok());
    });
    let tx_err = tx;
    let err_handle = thread::spawn(move || {
        for_each_line_lossy(stderr, |line| tx_err.send(line).is_ok());
    });

    for line in rx {
        reply(&format!("LOG {line}"));
        if let Some(event) = progress::observe(&line) {
            reply(&event.encode());
        }
    }

    let _ = out_handle.join();
    let _ = err_handle.join();

    child.wait().map_or(None, |status| status.code())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    Xbps,
    Apk,
    /// Neither package manager could be identified: nothing is run.
    Unknown,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Xbps => "xbps",
            Self::Apk => "apk",
            Self::Unknown => "unknown",
        }
    }
}

/// Identifies the package manager from os-release, falling back to which
/// tool is installed when the file is missing or names neither family.
fn detect_backend(release: Option<&str>, has_tool: impl Fn(&str) -> bool) -> Backend {
    if let Some(release) = release {
        if is_apk_os(release) {
            return Backend::Apk;
        }
        if is_void_os(release) {
            return Backend::Xbps;
        }
    }
    match (has_tool("xbps-install"), has_tool("apk")) {
        (true, false) => Backend::Xbps,
        (false, true) => Backend::Apk,
        _ => Backend::Unknown,
    }
}

/// Void and its derivatives (`ID_LIKE`).
fn is_void_os(release: &str) -> bool {
    release.lines().any(|line| {
        let value = |key: &str| line.strip_prefix(key).map(|v| v.trim_matches(['"', '\'']));
        let void = |id: &str| id == "void" || id == "voidlinux";
        value("ID=").is_some_and(void)
            || value("ID_LIKE=").is_some_and(|ids| ids.split_whitespace().any(void))
    })
}

/// Resolved once per process: every request, and the READY handshake the
/// GUI checks, must agree on one backend.
fn backend() -> Backend {
    static BACKEND: std::sync::OnceLock<Backend> = std::sync::OnceLock::new();
    *BACKEND.get_or_init(|| {
        let release = std::fs::read_to_string("/etc/os-release").ok();
        detect_backend(release.as_deref(), |tool| {
            ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
                .iter()
                .any(|dir| std::path::Path::new(dir).join(tool).is_file())
        })
    })
}

fn uses_apk() -> bool {
    backend() == Backend::Apk
}

/// Chimera, Alpine and their derivatives (`ID_LIKE`, e.g. postmarketOS).
fn is_apk_os(release: &str) -> bool {
    release.lines().any(|line| {
        let value = |key: &str| line.strip_prefix(key).map(|v| v.trim_matches(['"', '\'']));
        let apk_id = |id: &str| id == "chimera" || id == "alpine";
        value("ID=").is_some_and(apk_id)
            || value("ID_LIKE=").is_some_and(|ids| ids.split_whitespace().any(apk_id))
    })
}

fn apk_argv_for(verb: &str) -> Option<&'static [&'static str]> {
    Some(match verb {
        "INSTALL" => &["apk", "add", "--interactive=no", "--"],
        "UPDATE" => &["apk", "upgrade", "--interactive=no", "--"],
        "REMOVE" => &["apk", "del", "--interactive=no", "--"],
        _ => return None,
    })
}

fn valid_apk_package_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && !name.ends_with(".apk")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"+_.-".contains(&byte))
}

fn split_pkgnames(rest: &str) -> Vec<String> {
    rest.split_whitespace().map(str::to_owned).collect()
}

fn argv_for(verb: &str) -> Option<&'static [&'static str]> {
    Some(match verb {
        "INSTALL" => &["xbps-install", "-y", "--"],
        "REMOVE" => &["xbps-remove", "-y", "--"],
        "PURGE" => &["xbps-remove", "-y", "-R", "--"],
        "INSTALL_FORCE" => &["xbps-install", "-y", "-I", "--"],
        "REMOVE_FORCE" => &["xbps-remove", "-y", "-F", "--"],
        "PURGE_FORCE" => &["xbps-remove", "-y", "-R", "-F", "--"],
        "HOLD" => &["xbps-pkgdb", "-m", "hold", "--"],
        "UNHOLD" => &["xbps-pkgdb", "-m", "unhold", "--"],
        "REINSTALL" => &["xbps-install", "-f", "-y", "--"],
        "RECONFIGURE" => &["xbps-reconfigure", "-f", "--"],
        "DOWNLOAD" => &["xbps-install", "-D", "-y", "--"],
        "REPOLOCK" => &["xbps-pkgdb", "-m", "repolock", "--"],
        "REPOUNLOCK" => &["xbps-pkgdb", "-m", "repounlock", "--"],
        "MARKAUTO" => &["xbps-pkgdb", "-m", "auto", "--"],
        "MARKMANUAL" => &["xbps-pkgdb", "-m", "manual", "--"],
        _ => return None,
    })
}

/// The full `flatpak` argv for a FLATPAK_* line, always in the system
/// installation. `None` if `verb` is not a Flatpak verb; `Some(Err(..))`
/// if it is, but its arguments were rejected.
fn flatpak_argv<'a>(verb: &str, rest: &'a str) -> Option<Result<Vec<&'a str>, &'static str>> {
    Some(flatpak_args::parse(verb, rest)?.map(|command| {
        let mut argv = vec!["flatpak"];
        argv.extend(flatpak_args::args(&command, "--system", false));
        argv
    }))
}

fn handle_flatpak(verb: &str, rest: &str) -> bool {
    match flatpak_argv(verb, rest) {
        None => return false,
        Some(Err(reason)) => reply(&format!("ERROR {reason}")),
        Some(Ok(argv)) => {
            respond_ok_or(run_command(&argv) == Some(0), "flatpak operation failed");
        }
    }
    true
}

fn run_pkg_command(verb: &str, pkgs: &[String], err_msg: &str) {
    if uses_apk() && pkgs.iter().any(|name| !valid_apk_package_name(name)) {
        refuse("invalid APK package name");
        return;
    }
    let base = if uses_apk() {
        apk_argv_for(verb)
    } else {
        argv_for(verb)
    };
    let Some(base) = base else {
        if uses_apk() {
            refuse("operation is not supported by the APK backend");
            return;
        }
        eprintln!("caerus-helper: unknown verb: {verb}");
        refuse(err_msg);
        return;
    };
    let mut argv: Vec<&str> = base.to_vec();
    argv.extend(pkgs.iter().map(String::as_str));
    let code = run_command(&argv);
    respond_ok_or(code == Some(0), err_msg);
}

/// A reviewed plan travels on the command line after this marker:
/// `INSTALL foo @EXPECT foo-1.0_1:install,bar-2_1:install`.
const EXPECT_MARK: &str = " @EXPECT ";

/// Plan actions the GUI's preview and `xbps-* -n` both report.
const REVIEWED_ACTIONS: &[&str] = &[
    "install",
    "update",
    "reinstall",
    "remove",
    "configure",
    "hold",
    "download",
];

fn split_expect(line: &str) -> (&str, Option<&str>) {
    match line.split_once(EXPECT_MARK) {
        Some((command, expected)) => (command, Some(expected)),
        None => (line, None),
    }
}

/// Sorted `pkgver:action` entries of an `xbps-install -n` / `xbps-remove -n`
/// listing (`pkgver action arch repository installed-size download-size`).
/// `None` if any non-blank row is not a recognized transaction row, so an
/// unknown action can never be silently dropped from the comparison.
fn plan_entries(output: &str) -> Option<Vec<String>> {
    let mut entries = Vec::new();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let (pkgver, action) = (fields.next()?, fields.next()?);
        if !REVIEWED_ACTIONS.contains(&action) {
            return None;
        }
        entries.push(format!("{pkgver}:{action}"));
    }
    entries.sort();
    entries.dedup();
    Some(entries)
}

fn same_plan(expected: &str, actual_output: &str) -> bool {
    let mut expected: Vec<String> = expected
        .split(',')
        .filter(|e| !e.is_empty())
        .map(str::to_owned)
        .collect();
    expected.sort();
    expected.dedup();
    plan_entries(actual_output).is_some_and(|actual| expected == actual)
}

/// Library/kernel snapshot taken before the running install/remove command.
static RESTART_SNAPSHOT: std::sync::Mutex<Option<restarts::Snapshot>> = std::sync::Mutex::new(None);

fn take_restart_snapshot(verb: &str) {
    let snapshot = restarts::is_tracked_verb(verb).then(|| {
        restarts::take_snapshot(&restarts::Environment::system(), restarts::Limits::DEFAULT)
    });
    *RESTART_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
}

/// Report-only: names what needs a restart. Never restarts anything.
///
/// `ran` is true once the command's tool has run, whatever its exit code: a
/// failed or interrupted transaction may already have replaced libraries.
/// False only discards a snapshot nothing reported.
fn report_restarts_if_pending(ran: bool) {
    let snapshot = RESTART_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let (true, Some(snapshot)) = (ran, snapshot) {
        let report = restarts::compare(
            &restarts::Environment::system(),
            snapshot,
            restarts::Limits::DEFAULT,
        );
        for restart in report.events() {
            reply(&progress::Event::Restart(restart).encode());
        }
    }
}

/// Refuses a command before its tool runs: nothing to compare restarts for.
fn refuse(err_msg: &str) {
    report_restarts_if_pending(false);
    respond_ok_or(false, err_msg);
}

fn respond_ok_or(success: bool, err_msg: &str) {
    report_restarts_if_pending(true);
    reply(&progress::Event::Finished(success).encode());
    if success {
        reply("OK");
    } else {
        reply(&format!("ERROR {err_msg}"));
    }
}

const MANAGED_REPO_CONF: &str = "/etc/xbps.d/90-caerus.conf";
const ETC_XBPS_D: &str = "/etc/xbps.d";
const VENDOR_XBPS_D: &str = "/usr/share/xbps.d";

fn has_control_char(s: &str) -> bool {
    s.chars().any(char::is_control)
}

fn open_locked(path: &std::path::Path) -> Result<std::fs::File, String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

fn repo_dir_lock(dir: &str) -> Result<std::fs::File, String> {
    // Serialize each repository operation from discovery through override creation.
    open_locked(&std::path::Path::new(dir).join(".caerus.lock"))
}

use flatpak_args::valid_repo_url;

/// Makes each staged temporary name unique within the process.
static STAGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A complete replacement for one file, written beside it but not yet visible.
struct Staged {
    tmp: std::path::PathBuf,
    dest: std::path::PathBuf,
    /// Publish only if `dest` does not exist (a new vendor override).
    create_new: bool,
}

impl Drop for Staged {
    fn drop(&mut self) {
        // Already renamed or linked into place this is a harmless no-op error.
        let _ = std::fs::remove_file(&self.tmp);
    }
}

/// Writes `contents` to a hidden temporary file in `dest`'s directory,
/// copying the mode and owner of the file it will replace (0644 for a new
/// one) and flushing it to disk. A symlinked `dest` is replaced at its target.
fn stage(dest: &std::path::Path, contents: &str, create_new: bool) -> Result<Staged, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let fail = |e: io::Error| format!("{}: {e}", dest.display());
    let dest = if create_new {
        dest.to_path_buf()
    } else {
        std::fs::canonicalize(dest).map_err(fail)?
    };
    let dir = dest
        .parent()
        .ok_or_else(|| format!("{}: no parent", dest.display()))?;
    let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or("conf");
    let n = STAGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.caerus-{}-{n}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&tmp)
        .map_err(fail)?;
    let staged = Staged {
        tmp,
        dest: dest.clone(),
        create_new,
    };
    if !create_new {
        let meta = std::fs::metadata(&dest).map_err(fail)?;
        file.set_permissions(std::fs::Permissions::from_mode(meta.mode() & 0o7777))
            .map_err(fail)?;
        std::os::unix::fs::fchown(&file, Some(meta.uid()), Some(meta.gid())).map_err(fail)?;
    } else {
        // A restrictive umask must not leave a new list unreadable (0600) for
        // the GUI and unprivileged tools: set the mode explicitly.
        file.set_permissions(std::fs::Permissions::from_mode(0o644))
            .map_err(fail)?;
    }
    file.write_all(contents.as_bytes()).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    Ok(staged)
}

/// Publishes every staged file, then syncs the directories. If one fails, the
/// error names which destinations were already replaced.
fn commit_all(staged: Vec<Staged>) -> Result<(), String> {
    let mut done: Vec<String> = Vec::new();
    for item in &staged {
        let result = if item.create_new {
            // Fails if the path appeared since staging: a local override wins.
            std::fs::hard_link(&item.tmp, &item.dest)
        } else {
            std::fs::rename(&item.tmp, &item.dest)
        };
        match result {
            Ok(()) => done.push(item.dest.display().to_string()),
            Err(e) => {
                let committed = if done.is_empty() {
                    "no file was changed".to_string()
                } else {
                    format!("already changed: {}", done.join(", "))
                };
                return Err(format!("{}: {e} ({committed})", item.dest.display()));
            }
        }
    }
    let dirs: std::collections::BTreeSet<_> = staged
        .iter()
        .filter_map(|s| s.dest.parent().map(std::path::Path::to_path_buf))
        .collect();
    for dir in dirs {
        // Publication has already happened: say so, and which files changed.
        std::fs::File::open(&dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| {
                format!(
                    "{}: {e} (the changes were published but could not be flushed to disk; \
                     already changed: {})",
                    dir.display(),
                    done.join(", ")
                )
            })?;
    }
    Ok(())
}

fn add_repo(url: &str) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing to add a repository URL with control characters".to_string());
    }
    if !valid_repo_url(url) {
        return Err("repository must be an http(s)/ftp/file URL or an absolute path".to_string());
    }
    let _repo_lock = repo_dir_lock(ETC_XBPS_D)?;
    add_repo_to(url, std::path::Path::new(MANAGED_REPO_CONF))
}

fn add_repo_to(url: &str, conf: &std::path::Path) -> Result<(), String> {
    let existing = match std::fs::read_to_string(conf) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", conf.display())),
    };
    let line = format!("repository={url}");
    let mut updated = existing.clone().unwrap_or_default();
    if updated.lines().any(|l| l == line) {
        return Ok(());
    }
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&line);
    updated.push('\n');
    commit_all(vec![stage(conf, &updated, existing.is_none())?])
}

fn conf_paths(dir: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{dir}: {e}"))?;
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| format!("{dir}: {e}"))?.path();
        if path.extension().is_some_and(|e| e == "conf")
            && path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.'))
        {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

fn repo_line_state(line: &str, url: &str) -> Option<bool> {
    let line = line.trim();
    let (enabled, value) = if let Some(value) = line.strip_prefix("repository=") {
        (true, value)
    } else {
        let value = line.strip_prefix("#repository=")?;
        (false, value)
    };
    (value.trim() == url).then_some(enabled)
}

fn rewrite_repo_lines(contents: &str, url: &str, enable: bool) -> (String, bool) {
    use std::fmt::Write as _;

    let mut hit = false;
    let mut updated = String::new();
    for line in contents.lines() {
        if repo_line_state(line, url).is_some_and(|enabled| enabled != enable) {
            hit = true;
            let prefix = if enable {
                "repository="
            } else {
                "#repository="
            };
            let _ = writeln!(updated, "{prefix}{url}");
        } else {
            let _ = writeln!(updated, "{line}");
        }
    }
    (updated, hit)
}

fn toggle_repo(url: &str, enable: bool) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing to toggle a repository URL with control characters".to_string());
    }
    toggle_repo_in_dirs(url, enable, ETC_XBPS_D, VENDOR_XBPS_D)
}

fn toggle_repo_in_dirs(
    url: &str,
    enable: bool,
    etc_dir: &str,
    vendor_dir: &str,
) -> Result<(), String> {
    let _repo_lock = repo_dir_lock(etc_dir)?;
    // Stage every affected file first so a failure leaves all of them intact.
    let mut staged = Vec::new();
    // Two names can resolve to one file (a symlink): stage it once.
    let mut seen = std::collections::HashSet::new();
    for path in conf_paths(etc_dir)? {
        let contents =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (updated, hit) = rewrite_repo_lines(&contents, url, enable);
        if hit && seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
            staged.push(stage(&path, &updated, false)?);
        }
    }
    if !enable {
        for path in conf_paths(vendor_dir)? {
            let contents =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let (copy, hit) = rewrite_repo_lines(&contents, url, false);
            let Some(name) = path.file_name().filter(|_| hit) else {
                continue;
            };
            let target = std::path::Path::new(etc_dir).join(name);
            // An /etc file shadows its vendor counterpart even when it
            // contains no matching repository: never replace that override.
            if target.exists() {
                continue;
            }
            staged.push(stage(&target, &copy, true)?);
        }
    }
    commit_all(staged)
}

fn remove_repo(url: &str) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing to remove a repository URL with control characters".to_string());
    }
    remove_repo_in_dir(url, ETC_XBPS_D)
}

fn remove_repo_in_dir(url: &str, etc_dir: &str) -> Result<(), String> {
    use std::fmt::Write as _;
    let _repo_lock = repo_dir_lock(etc_dir)?;
    let mut staged = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for path in conf_paths(etc_dir)? {
        // An unreadable file may still define the repository: fail, don't skip.
        let contents =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut updated = String::new();
        let mut hit = false;
        for line in contents.lines() {
            if repo_line_state(line, url).is_some() {
                hit = true;
            } else {
                let _ = writeln!(updated, "{line}");
            }
        }
        if hit && seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
            staged.push(stage(&path, &updated, false)?);
        }
    }
    commit_all(staged)
}

const PKG_VERBS: &[(&str, &str)] = &[
    ("INSTALL", "install failed"),
    ("UPDATE", "package upgrade failed"),
    ("REMOVE", "remove failed"),
    ("PURGE", "purge failed"),
    ("INSTALL_FORCE", "forced install failed"),
    ("REMOVE_FORCE", "forced remove failed"),
    ("PURGE_FORCE", "forced purge failed"),
    ("HOLD", "hold failed"),
    ("UNHOLD", "unhold failed"),
    ("REINSTALL", "reinstall failed"),
    ("RECONFIGURE", "reconfigure failed"),
    ("DOWNLOAD", "download failed"),
    ("REPOLOCK", "repo-lock failed"),
    ("REPOUNLOCK", "repo-unlock failed"),
    ("MARKAUTO", "marking automatic failed"),
    ("MARKMANUAL", "marking manual failed"),
];

const FIXED_VERBS: &[(&str, &[&str], &str)] = &[
    ("SYNC", &["xbps-install", "-S"], "sync failed"),
    ("CLEANCACHE", &["xbps-remove", "-O"], "cache cleanup failed"),
    (
        "RECONFIGURE_ALL",
        &["xbps-reconfigure", "-f", "-a"],
        "reconfigure-all failed",
    ),
    (
        "VERIFY",
        &[
            "xbps-pkgdb",
            "-a",
            "--checks",
            "files,dependencies,alternatives,pkgdb",
        ],
        "verification failed",
    ),
];

enum KeyMsg {
    Line(String),
    Prompt,
}

fn is_valid_fingerprint(fp: &str) -> bool {
    fp.len() >= 8 && fp.contains(':') && fp.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
}

fn fingerprint_in(line: &str) -> Option<String> {
    let (_, rest) = line.split_once("Fingerprint:")?;
    let fp = rest.trim().to_ascii_lowercase();
    is_valid_fingerprint(&fp).then_some(fp)
}

fn stream_key_msgs<R: Read + Send + 'static>(src: R, tx: mpsc::Sender<KeyMsg>) {
    thread::spawn(move || {
        let mut src = src;
        let mut pending = String::new();
        let mut buf = [0u8; 512];
        while let Ok(n) = src.read(&mut buf) {
            if n == 0 {
                break;
            }
            pending.push_str(&String::from_utf8_lossy(&buf[..n]));
            while let Some(i) = pending.find('\n') {
                let line: String = pending.drain(..=i).collect();
                if tx.send(KeyMsg::Line(line.trim_end().to_owned())).is_err() {
                    return;
                }
            }
            if pending.trim_end().ends_with("[Y/n]") {
                pending.clear();
                if tx.send(KeyMsg::Prompt).is_err() {
                    return;
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(KeyMsg::Line(pending));
        }
    });
}

fn run_sync_pinned(fingerprint: &str) -> Option<i32> {
    let mut child = Command::new("xbps-install")
        .arg("-S")
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| eprintln!("caerus-helper: spawn xbps-install: {e}"))
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let (tx, rx) = mpsc::channel::<KeyMsg>();
    stream_key_msgs(child.stdout.take()?, tx.clone());
    stream_key_msgs(child.stderr.take()?, tx);

    let mut seen: Option<String> = None;
    let mut mismatch = false;
    for msg in rx {
        match msg {
            KeyMsg::Line(line) => {
                if let Some(fp) = fingerprint_in(&line) {
                    seen = Some(fp);
                }
                reply(&format!("LOG {line}"));
            }
            KeyMsg::Prompt => {
                let ok = consume_fingerprint(&mut seen, fingerprint);
                if !ok {
                    mismatch = true;
                    reply(&format!(
                        "LOG refusing to import a key whose fingerprint is not {fingerprint}"
                    ));
                }
                let _ = stdin.write_all(if ok { b"y\n" } else { b"n\n" });
                let _ = stdin.flush();
            }
        }
    }
    drop(stdin);
    let code = child.wait().ok().and_then(|s| s.code());
    if mismatch {
        None
    } else {
        code
    }
}

// A fingerprint authorizes one prompt only, never a later repository's key.
fn consume_fingerprint(seen: &mut Option<String>, expected: &str) -> bool {
    seen.take().as_deref() == Some(expected)
}

fn handle_sync_trust(rest: &str) {
    let fp = rest.trim().to_ascii_lowercase();
    if !is_valid_fingerprint(&fp) {
        reply("ERROR invalid key fingerprint");
        return;
    }
    respond_ok_or(run_sync_pinned(&fp) == Some(0), "sync failed");
}

/// Sends one line to the GUI. A GUI that is gone (crashed, killed, logged out)
/// is not an error: `println!` would panic, and the package manager, writing
/// to this process, would then be killed in the middle of a transaction.
fn reply(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// Like [`respond_result`], first relaying warnings (something was published
/// but could not be fully flushed) as log lines.
fn respond_with_warnings(result: Result<Vec<String>, String>) {
    match result {
        Ok(warnings) => {
            for warning in warnings {
                reply(&format!("LOG warning: {warning}"));
            }
            respond_result(Ok(()));
        }
        Err(e) => respond_result(Err(e)),
    }
}

fn respond_result(result: Result<(), String>) {
    match result {
        Ok(()) => respond_ok_or(true, ""),
        Err(e) => respond_ok_or(false, &e),
    }
}

fn handle_upgrade() {
    const EBUSY: i32 = 16;
    if uses_apk() {
        respond_ok_or(
            run_command(&["apk", "upgrade", "--interactive=no"]) == Some(0),
            "system upgrade failed",
        );
        return;
    }
    let code = run_command(&["xbps-install", "-y", "-u"]);
    if code == Some(EBUSY) {
        // xbps and its libraries were already replaced.
        report_restarts_if_pending(true);
        reply("ERROR xbps updated itself; run Full System Upgrade again to preview the remaining updates");
        return;
    }
    respond_ok_or(code == Some(0), "upgrade failed");
}

fn handle_vkpurge(rest: &str) {
    let versions = split_pkgnames(rest);
    if versions.is_empty() {
        reply("ERROR no kernel versions specified");
    } else if versions.iter().any(|v| v.starts_with('-')) {
        reply("ERROR kernel version must not start with '-'");
    } else {
        let mut argv: Vec<&str> = vec!["vkpurge", "rm"];
        argv.extend(versions.iter().map(String::as_str));
        let code = run_command(&argv);
        respond_ok_or(code == Some(0), "kernel purge failed");
    }
}

fn handle_confnew(verb: &str, rest: &str) {
    let flavor = if uses_apk() {
        confnew_names::Flavor::Apk
    } else {
        confnew_names::Flavor::Xbps
    };
    let env = confnew::Environment::system();
    let result = if verb == "CONFNEW_ACCEPT" {
        confnew_names::parse_accept_args(rest)
            .map_err(str::to_string)
            .and_then(|(path, pending, base)| {
                confnew::accept(&env, path, flavor, &pending, base.as_ref())
            })
    } else {
        confnew_names::parse_discard_args(rest)
            .map_err(str::to_string)
            .and_then(|(path, pending)| confnew::discard(&env, path, flavor, &pending))
    };
    respond_result(result.map(|message| reply(&format!("LOG {message}"))));
}

fn handle_alternative(rest: &str) {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() != 2 {
        reply("ERROR expected: ALTERNATIVE <group> <pkgname>");
    } else if parts.iter().any(|p| p.starts_with('-')) {
        reply("ERROR group/pkgname must not start with '-'");
    } else {
        let code = run_command(&["xbps-alternatives", "-g", parts[0], "-s", parts[1]]);
        respond_ok_or(code == Some(0), "setting alternative failed");
    }
}

fn handle_repo(verb: &str, url: &str) -> bool {
    let url = url.trim();
    if url.is_empty() {
        reply("ERROR no url specified");
        return true;
    }
    if uses_apk() {
        match verb {
            "ADDREPO" | "REMOVEREPO" => match apk_repo_line::parse_line(url) {
                Some((format, url)) if verb == "ADDREPO" => {
                    respond_with_warnings(apk_repo::add_repo(format, &url));
                }
                Some((format, url)) => {
                    respond_with_warnings(apk_repo::remove_repo(format, &url));
                }
                None => reply("ERROR expected a repository URL, optionally prefixed with v3"),
            },
            "ENABLEREPO" | "DISABLEREPO" => {
                reply(
                    "ERROR enabling or disabling repositories is not supported by the APK backend",
                );
            }
            _ => return false,
        }
        return true;
    }
    match verb {
        "ADDREPO" => respond_result(add_repo(url)),
        "REMOVEREPO" => respond_result(remove_repo(url)),
        "ENABLEREPO" => respond_result(toggle_repo(url, true)),
        "DISABLEREPO" => respond_result(toggle_repo(url, false)),
        _ => return false,
    }
    true
}

fn handle_line(line: &str) {
    if backend() == Backend::Unknown {
        reply("ERROR could not identify the system's package manager; nothing was run");
        return;
    }
    if line == "UPGRADE" {
        handle_upgrade();
        return;
    }
    if uses_apk()
        && ["VKPURGE", "ALTERNATIVE", "SYNC_TRUST"]
            .iter()
            .any(|verb| line == *verb || line.starts_with(&format!("{verb} ")))
    {
        reply("ERROR operation is not supported by the APK backend");
        return;
    }
    if uses_apk() && line == "SYNC" {
        respond_ok_or(
            run_command(&["apk", "update"]) == Some(0),
            "repository update failed",
        );
        return;
    }
    if uses_apk() && ["ORPHANS", "CLEANCACHE", "RECONFIGURE_ALL", "VERIFY"].contains(&line) {
        reply("ERROR operation is not supported by the APK backend");
        return;
    }
    if let Some((_, argv, err)) = FIXED_VERBS.iter().find(|(v, _, _)| *v == line) {
        if uses_apk() {
            reply("ERROR operation is not supported by the APK backend");
            return;
        }
        respond_ok_or(run_command(argv) == Some(0), err);
        return;
    }
    let Some((verb, rest)) = line.split_once(' ') else {
        reply(&format!("ERROR unknown command: {line}"));
        return;
    };
    if let Some((_, err)) = PKG_VERBS.iter().find(|(v, _)| *v == verb) {
        let pkgs = split_pkgnames(rest);
        if pkgs.is_empty() {
            reply("ERROR no packages specified");
        } else {
            run_pkg_command(verb, &pkgs, err);
        }
        return;
    }
    match verb {
        "VKPURGE" => handle_vkpurge(rest),
        "CONFNEW_ACCEPT" | "CONFNEW_DISCARD" => handle_confnew(verb, rest),
        "ALTERNATIVE" => handle_alternative(rest),
        "APK_ADDREPO" if uses_apk() => respond_with_warnings(apk_repo::add_repo_command(rest)),
        "APK_ADDREPO" => reply("ERROR APK_ADDREPO is only supported by the APK backend"),
        "APK_ADDKEY" if uses_apk() => respond_with_warnings(apk_repo::add_key_command(rest)),
        "APK_ADDKEY" => reply("ERROR APK_ADDKEY is only supported by the APK backend"),
        "SYNC_TRUST" if uses_apk() => {
            reply("ERROR repository key pinning is not supported by the APK backend");
        }
        "SYNC_TRUST" => handle_sync_trust(rest),
        _ if handle_flatpak(verb, rest) => {}
        _ if handle_repo(verb, rest) => {}
        _ => reply(&format!("ERROR unknown command: {line}")),
    }
}

/// The command text of a received line. The line reader already removed the
/// terminator; only the CONFNEW verbs keep any trailing whitespace, so a path
/// ending in a tab or space is rejected (control-character and argument
/// checks) instead of being silently rewritten.
fn protocol_line(line: &str) -> &str {
    if line.starts_with("CONFNEW_") {
        line
    } else {
        line.trim_end()
    }
}

fn main() {
    assert_root();

    // The GUI compares this with the backend it was built for before it
    // sends any command.
    reply(&format!(
        "READY backend={} reviewed=1 progress=1",
        backend().name()
    ));

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = protocol_line(&line);

        if line == "QUIT" {
            reply("OK");
            break;
        }
        if has_control_char(line) {
            reply("ERROR command contains control characters");
            continue;
        }
        let (line, expected) = split_expect(line);
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        // Key content is not a package name: report only the leading words
        // (format, URL, file name).
        let names = match verb {
            "APK_ADDKEY" => split_pkgnames(rest).into_iter().take(1).collect(),
            "APK_ADDREPO" => split_pkgnames(rest).into_iter().take(3).collect(),
            _ => split_pkgnames(rest),
        };
        let event = progress::Event::Command {
            verb: verb.into(),
            names,
        }
        .encode();
        debug_assert!(progress::Event::parse(&event).is_some());
        reply(&event);
        take_restart_snapshot(verb);
        if let Some(expected) = expected {
            respond_result(reviewed::run(
                backend(),
                verb,
                &split_pkgnames(rest),
                expected,
            ));
            report_restarts_if_pending(false);
            continue;
        }
        handle_line(line);
        // A command that never reached respond_ok_or leaves nothing pending.
        report_restarts_if_pending(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) struct RepoFixture(std::path::PathBuf);

    impl RepoFixture {
        pub(super) fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "caerus-helper-repos-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos())
            ));
            std::fs::create_dir_all(path.join("etc")).expect("create fixture etc directory");
            std::fs::create_dir_all(path.join("vendor")).expect("create fixture vendor directory");
            Self(path)
        }

        pub(super) fn etc(&self) -> std::path::PathBuf {
            self.0.join("etc")
        }

        fn vendor(&self) -> std::path::PathBuf {
            self.0.join("vendor")
        }
    }

    impl Drop for RepoFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Not a test by itself: the process
    /// `a_vanished_gui_does_not_stop_the_running_command` starts.
    #[test]
    #[ignore = "started by another test"]
    fn relay_child() {
        if let Ok(script) = std::env::var("CAERUS_TEST_RELAY") {
            run_command(&["/bin/sh", "-c", &script]);
        }
    }

    #[test]
    fn a_vanished_gui_does_not_stop_the_running_command() {
        let fixture = RepoFixture::new();
        let done = fixture.etc().join("done");
        let script = format!(
            "i=0; while [ $i -lt 20 ]; do echo working; i=$((i+1)); sleep 0.02; done; echo > '{}'",
            done.display()
        );
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::relay_child", "--ignored", "--nocapture"])
            .env("CAERUS_TEST_RELAY", script)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().contains("LOG working")));
        drop(lines);
        let _ = child.wait();
        assert!(done.exists(), "the command was cut off");
    }

    #[test]
    fn only_confnew_lines_keep_trailing_whitespace() {
        assert_eq!(protocol_line("INSTALL foo \t"), "INSTALL foo");
        assert_eq!(
            protocol_line("CONFNEW_DISCARD /etc/a.new-1_1\t"),
            "CONFNEW_DISCARD /etc/a.new-1_1\t"
        );
        assert!(has_control_char(protocol_line(
            "CONFNEW_DISCARD /etc/a.new-1_1 1:2:3:4\t"
        )));
        assert!(confnew_names::parse_discard_args("/etc/a.new-1_1 1:2:3:4 ").is_err());
    }

    #[test]
    fn adding_a_repository_with_a_dangling_configuration_link_fails() {
        let fixture = RepoFixture::new();
        let conf = fixture.etc().join("90-caerus.conf");
        std::os::unix::fs::symlink("missing.conf", &conf).unwrap();
        assert!(add_repo_to("https://example.org/repo", &conf).is_err());
    }

    #[test]
    fn edits_replace_atomically_keep_the_mode_and_leave_no_temporary_files() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        let conf = fixture.etc().join("10-main.conf");
        std::fs::write(&conf, format!("repository={url}\nkeep=yes\n")).expect("write");
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let etc = fixture.etc();
        remove_repo_in_dir(url, etc.to_str().expect("utf-8")).expect("remove");
        assert_eq!(std::fs::read_to_string(&conf).expect("read"), "keep=yes\n");
        assert_eq!(
            std::fs::metadata(&conf).expect("meta").permissions().mode() & 0o777,
            0o600
        );
        let stray: Vec<_> = std::fs::read_dir(&etc)
            .expect("list")
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(stray.is_empty());
    }

    #[test]
    fn two_names_for_one_file_are_edited_once() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        let main = fixture.etc().join("20-main.conf");
        std::fs::write(&main, format!("repository={url}\nkeep=yes\n")).expect("write");
        std::os::unix::fs::symlink(&main, fixture.etc().join("10-alias.conf")).expect("link");
        let etc = fixture.etc();
        remove_repo_in_dir(url, etc.to_str().expect("utf-8")).expect("remove through alias");
        assert_eq!(std::fs::read_to_string(&main).expect("read"), "keep=yes\n");
    }

    #[test]
    fn removing_a_repository_fails_when_a_config_file_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        let conf = fixture.etc().join("10-main.conf");
        std::fs::write(&conf, format!("repository={url}\n")).expect("write");
        std::fs::set_permissions(&conf, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        // Root ignores the mode; the property only holds for an ordinary user.
        if std::fs::read_to_string(&conf).is_ok() {
            return;
        }
        let etc = fixture.etc();
        let err = remove_repo_in_dir(url, etc.to_str().expect("utf-8")).expect_err("must fail");
        assert!(err.contains("10-main.conf"), "{err}");
    }

    #[test]
    fn disabling_repo_updates_all_local_duplicates_and_preserves_shadowing_override() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        std::fs::write(
            fixture.etc().join("10-first.conf"),
            format!("#repository={url}\nfirst-setting=yes\n"),
        )
        .expect("write first local fixture");
        std::fs::write(
            fixture.etc().join("90-vendor.conf"),
            format!("repository={url}  \nlocal-setting=keep\n"),
        )
        .expect("write shadowing local fixture");
        std::fs::write(
            fixture.vendor().join("90-vendor.conf"),
            format!("repository={url}\nvendor-setting=keep\n"),
        )
        .expect("write vendor fixture");
        std::fs::write(
            fixture.etc().join("99-last.conf"),
            format!("repository={url}\nlast-setting=yes\n"),
        )
        .expect("write last local fixture");

        toggle_repo_in_dirs(
            url,
            false,
            fixture.etc().to_str().expect("fixture path is UTF-8"),
            fixture.vendor().to_str().expect("fixture path is UTF-8"),
        )
        .expect("disable repository in fixture");

        assert_eq!(
            std::fs::read_to_string(fixture.etc().join("10-first.conf"))
                .expect("read first local fixture"),
            format!("#repository={url}\nfirst-setting=yes\n")
        );
        assert_eq!(
            std::fs::read_to_string(fixture.etc().join("90-vendor.conf"))
                .expect("read shadowing local fixture"),
            format!("#repository={url}\nlocal-setting=keep\n")
        );
        assert_eq!(
            std::fs::read_to_string(fixture.etc().join("99-last.conf"))
                .expect("read last local fixture"),
            format!("#repository={url}\nlast-setting=yes\n")
        );
        assert_eq!(
            std::fs::read_to_string(fixture.vendor().join("90-vendor.conf"))
                .expect("read vendor fixture"),
            format!("repository={url}\nvendor-setting=keep\n")
        );
    }

    #[test]
    fn disabling_vendor_repo_writes_overrides_for_all_effective_vendor_duplicates() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        for name in ["10-vendor.conf", "20-vendor.conf"] {
            std::fs::write(
                fixture.vendor().join(name),
                format!("repository={url}\nvendor-setting={name}\n"),
            )
            .expect("write vendor fixture");
        }

        toggle_repo_in_dirs(
            url,
            false,
            fixture.etc().to_str().expect("fixture path is UTF-8"),
            fixture.vendor().to_str().expect("fixture path is UTF-8"),
        )
        .expect("disable vendor repository in fixture");

        for name in ["10-vendor.conf", "20-vendor.conf"] {
            assert_eq!(
                std::fs::read_to_string(fixture.etc().join(name))
                    .expect("read generated local override"),
                format!("#repository={url}\nvendor-setting={name}\n")
            );
        }
    }

    #[test]
    fn vendor_disable_preserves_same_name_override_with_only_custom_repository() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        let custom_url = "https://custom.example/current";
        let local = fixture.etc().join("50-custom.conf");
        let vendor = fixture.vendor().join("50-custom.conf");
        let local_contents = format!("repository={custom_url}\ncustom-setting=keep\n");
        std::fs::write(&local, &local_contents).expect("write local override");
        std::fs::write(&vendor, format!("repository={url}\nvendor-setting=keep\n"))
            .expect("write vendor config");

        toggle_repo_in_dirs(
            url,
            false,
            fixture.etc().to_str().expect("fixture path is UTF-8"),
            fixture.vendor().to_str().expect("fixture path is UTF-8"),
        )
        .expect("disable shadowed vendor repository");

        assert_eq!(
            std::fs::read_to_string(local).expect("read local override"),
            local_contents
        );
        assert_eq!(
            std::fs::read_to_string(vendor).expect("read vendor config"),
            format!("repository={url}\nvendor-setting=keep\n")
        );
    }

    #[test]
    fn remove_repo_matches_whitespace_normalized_lines() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        let path = fixture.etc().join("10-repos.conf");
        std::fs::write(
            &path,
            format!(" repository={url}  \n#repository={url} \nrepository=https://keep.example\n"),
        )
        .expect("write repository fixture");

        remove_repo_in_dir(url, fixture.etc().to_str().expect("fixture path is UTF-8"))
            .expect("remove matching repository lines");

        assert_eq!(
            std::fs::read_to_string(path).expect("read repository fixture"),
            "repository=https://keep.example\n"
        );
    }

    #[test]
    fn purge_uses_recursive_removal_flag() {
        assert_eq!(
            argv_for("PURGE"),
            Some(["xbps-remove", "-y", "-R", "--"].as_slice())
        );
    }

    #[test]
    fn purge_force_combines_recursive_and_force_flags() {
        assert_eq!(
            argv_for("PURGE_FORCE"),
            Some(["xbps-remove", "-y", "-R", "-F", "--"].as_slice())
        );
    }

    #[test]
    fn remove_vs_remove_force() {
        assert_eq!(
            argv_for("REMOVE"),
            Some(["xbps-remove", "-y", "--"].as_slice())
        );
        assert_eq!(
            argv_for("REMOVE_FORCE"),
            Some(["xbps-remove", "-y", "-F", "--"].as_slice())
        );
    }

    #[test]
    fn install_vs_install_force() {
        assert_eq!(
            argv_for("INSTALL"),
            Some(["xbps-install", "-y", "--"].as_slice())
        );
        assert_eq!(
            argv_for("INSTALL_FORCE"),
            Some(["xbps-install", "-y", "-I", "--"].as_slice())
        );
    }

    #[test]
    fn hold_and_unhold_are_distinct_pkgdb_modes() {
        assert_eq!(
            argv_for("HOLD"),
            Some(["xbps-pkgdb", "-m", "hold", "--"].as_slice())
        );
        assert_eq!(
            argv_for("UNHOLD"),
            Some(["xbps-pkgdb", "-m", "unhold", "--"].as_slice())
        );
    }

    #[test]
    fn repolock_and_repounlock_are_distinct_pkgdb_modes() {
        assert_eq!(
            argv_for("REPOLOCK"),
            Some(["xbps-pkgdb", "-m", "repolock", "--"].as_slice())
        );
        assert_eq!(
            argv_for("REPOUNLOCK"),
            Some(["xbps-pkgdb", "-m", "repounlock", "--"].as_slice())
        );
    }

    #[test]
    fn markauto_and_markmanual_are_distinct_pkgdb_modes() {
        assert_eq!(
            argv_for("MARKAUTO"),
            Some(["xbps-pkgdb", "-m", "auto", "--"].as_slice())
        );
        assert_eq!(
            argv_for("MARKMANUAL"),
            Some(["xbps-pkgdb", "-m", "manual", "--"].as_slice())
        );
    }

    #[test]
    fn reinstall_forces_reinstallation() {
        assert_eq!(
            argv_for("REINSTALL"),
            Some(["xbps-install", "-f", "-y", "--"].as_slice())
        );
    }

    #[test]
    fn reconfigure_forces_reconfiguration() {
        assert_eq!(
            argv_for("RECONFIGURE"),
            Some(["xbps-reconfigure", "-f", "--"].as_slice())
        );
    }

    #[test]
    fn download_does_not_pass_yes_alone_but_fetch_flag() {
        assert_eq!(
            argv_for("DOWNLOAD"),
            Some(["xbps-install", "-D", "-y", "--"].as_slice())
        );
    }

    #[test]
    fn unknown_verb_has_no_mapping() {
        assert_eq!(argv_for("NOT_A_REAL_VERB"), None);
    }

    #[test]
    fn flatpak_verbs_map_to_system_scope_argv() {
        assert_eq!(
            flatpak_argv("FLATPAK_INSTALL", "flathub org.example.App//stable"),
            Some(Ok(vec![
                "flatpak",
                "install",
                "--system",
                "--noninteractive",
                "-y",
                "--",
                "flathub",
                "org.example.App//stable"
            ]))
        );
        assert_eq!(
            flatpak_argv("FLATPAK_REMOTE_REMOVE", "flathub"),
            Some(Ok(vec![
                "flatpak",
                "remote-delete",
                "--system",
                "--",
                "flathub"
            ]))
        );
        assert_eq!(flatpak_argv("NOT_A_REAL_VERB", "x"), None);
    }

    #[test]
    fn rejected_flatpak_arguments_get_a_specific_error_not_unknown_command() {
        assert_eq!(
            flatpak_argv("FLATPAK_INSTALL", "flathub -x"),
            Some(Err("invalid flatpak ref"))
        );
        assert_eq!(
            flatpak_argv("FLATPAK_REMOVE", ""),
            Some(Err("invalid flatpak ref"))
        );
        assert_eq!(
            flatpak_argv("FLATPAK_REMOTE_ADD", "flathub javascript:alert(1)"),
            Some(Err("invalid repository URL"))
        );
    }

    #[test]
    fn line_reader_survives_invalid_utf8_and_keeps_the_last_line() {
        let data: &[u8] = b"first\n\xff\xfe bad\nlast without newline";
        let mut lines = Vec::new();
        for_each_line_lossy(data, |l| {
            lines.push(l);
            true
        });
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert!(lines[1].contains('\u{fffd}') && lines[1].ends_with("bad"));
        assert_eq!(lines[2], "last without newline");
    }

    #[test]
    fn backend_is_identified_once_and_unknown_is_not_xbps() {
        let none = |_: &str| false;
        assert_eq!(detect_backend(Some("ID=void\n"), none), Backend::Xbps);
        assert_eq!(
            detect_backend(Some("ID=derivative\nID_LIKE=\"void\"\n"), none),
            Backend::Xbps
        );
        assert_eq!(detect_backend(Some("ID=alpine\n"), none), Backend::Apk);
        assert_eq!(detect_backend(None, none), Backend::Unknown);
        assert_eq!(detect_backend(Some("ID=debian\n"), none), Backend::Unknown);
        assert_eq!(detect_backend(None, |t| t == "xbps-install"), Backend::Xbps);
        assert_eq!(detect_backend(None, |t| t == "apk"), Backend::Apk);
        assert_eq!(detect_backend(None, |_| true), Backend::Unknown);
    }

    #[test]
    fn reviewed_plans_are_compared_against_the_dry_run() {
        let dry_run = "cmatrix-2.0_2 install x86_64 https://r/current 22656 9109\n\
                       wtype-0.5_1 remove x86_64 https://r/current 25290 10152\n";
        assert!(same_plan(
            "cmatrix-2.0_2:install,wtype-0.5_1:remove",
            dry_run
        ));
        // Order does not matter; a different version or an extra package does.
        assert!(same_plan(
            "wtype-0.5_1:remove,cmatrix-2.0_2:install",
            dry_run
        ));
        assert!(!same_plan(
            "cmatrix-2.0_3:install,wtype-0.5_1:remove",
            dry_run
        ));
        assert!(!same_plan("cmatrix-2.0_2:install", dry_run));
        assert!(!same_plan("", dry_run));
        assert!(same_plan("", ""));
        // An unrecognized or malformed row invalidates the whole dry run.
        let odd = format!("{dry_run}odd-1_1 comment x86_64 https://r/current 1 1\n");
        assert!(!same_plan("cmatrix-2.0_2:install,wtype-0.5_1:remove", &odd));
        assert!(!same_plan("", "garbage\n"));
        assert_eq!(
            split_expect("INSTALL a b @EXPECT a-1_1:install"),
            ("INSTALL a b", Some("a-1_1:install"))
        );
        assert_eq!(split_expect("INSTALL a"), ("INSTALL a", None));
    }

    #[test]
    fn real_dry_run_output_parses_when_xbps_is_installed() {
        let Ok(out) = Command::new("xbps-install")
            .args(["-n", "-f", "--", "xbps"])
            .env("LC_ALL", "C")
            .output()
        else {
            return;
        };
        if !out.status.success() {
            return; // no repository data or xbps not installed in this environment
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let entries = plan_entries(&text).expect("recognized rows");
        assert!(
            entries
                .iter()
                .any(|e| e.starts_with("xbps-") && e.ends_with(":reinstall")),
            "{entries:?} from {text:?}"
        );
        assert!(same_plan(&entries.join(","), &text));
    }

    #[test]
    fn split_pkgnames_splits_on_whitespace() {
        assert_eq!(
            split_pkgnames("foo bar baz"),
            vec!["foo".to_string(), "bar".to_string(), "baz".to_string()]
        );
        assert_eq!(split_pkgnames(""), Vec::<String>::new());
        assert_eq!(split_pkgnames("  foo   bar  "), vec!["foo", "bar"]);
    }

    #[test]
    fn repo_urls_are_validated() {
        assert!(valid_repo_url("https://repo-default.voidlinux.org/current"));
        assert!(valid_repo_url("/var/cache/local-repo"));
        assert!(!valid_repo_url("javascript:alert(1)"));
        assert!(!valid_repo_url("https://a b"));
        assert!(!valid_repo_url(""));
    }

    #[test]
    fn fingerprints_are_parsed_and_validated() {
        let line = "Fingerprint: 3D:22:2e:eb:26:a5:15:a8:e3:91:c9:eb:97:4e:c6:94";
        assert_eq!(
            fingerprint_in(line).as_deref(),
            Some("3d:22:2e:eb:26:a5:15:a8:e3:91:c9:eb:97:4e:c6:94")
        );
        assert_eq!(fingerprint_in("Fingerprint: not a key"), None);
        assert_eq!(fingerprint_in("no key here"), None);
        assert!(!is_valid_fingerprint(""));
        assert!(!is_valid_fingerprint("zz:zz:zz:zz"));
        assert!(!is_valid_fingerprint("--foo"));
    }

    #[test]
    fn each_key_prompt_requires_a_fresh_matching_fingerprint() {
        let expected = "3d:22:2e:eb:26:a5:15:a8:e3:91:c9:eb:97:4e:c6:94";
        let mut seen = Some(expected.to_string());
        assert!(consume_fingerprint(&mut seen, expected));
        assert!(!consume_fingerprint(&mut seen, expected));
        seen = Some("another key".to_string());
        assert!(!consume_fingerprint(&mut seen, expected));
        assert!(seen.is_none());
        seen = Some(expected.to_string());
        assert!(consume_fingerprint(&mut seen, expected));
    }

    #[test]
    fn every_pkg_verb_has_an_argv() {
        for (verb, _) in PKG_VERBS {
            if *verb == "UPDATE" {
                assert!(argv_for(verb).is_none());
                assert!(apk_argv_for(verb).is_some());
            } else {
                assert!(argv_for(verb).is_some(), "{verb}");
            }
        }
    }

    #[test]
    fn apk_argv_only_maps_operations_with_matching_semantics() {
        assert_eq!(
            apk_argv_for("INSTALL"),
            Some(["apk", "add", "--interactive=no", "--"].as_slice())
        );
        assert_eq!(
            apk_argv_for("REMOVE"),
            Some(["apk", "del", "--interactive=no", "--"].as_slice())
        );
        assert_eq!(
            apk_argv_for("UPDATE"),
            Some(["apk", "upgrade", "--interactive=no", "--"].as_slice())
        );
        assert_eq!(apk_argv_for("PURGE"), None);
        assert_eq!(apk_argv_for("DOWNLOAD"), None);
        assert_eq!(apk_argv_for("HOLD"), None);
        assert_eq!(apk_argv_for("INSTALL_FORCE"), None);
    }

    #[test]
    fn apk_backend_is_used_on_chimera_alpine_and_derivatives() {
        assert!(is_apk_os("NAME=\"Chimera\"\nID=\"chimera\"\n"));
        assert!(is_apk_os(
            "NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.24.3\n"
        ));
        assert!(is_apk_os("ID=postmarketos\nID_LIKE=\"alpine\"\n"));
        assert!(is_apk_os("ID=hybrid\nID_LIKE=chimera\n"));
        assert!(!is_apk_os("NAME=\"Void\"\nID=\"void\"\n"));
        assert!(!is_apk_os("ID=debian\nID_LIKE=\"ubuntu alpinelike\"\n"));
        assert!(!is_apk_os("VERSION_ID=alpine\n"));
    }

    #[test]
    fn apk_package_names_reject_paths_and_package_files() {
        assert!(valid_apk_package_name("libfoo+bar"));
        assert!(!valid_apk_package_name("--help"));
        assert!(!valid_apk_package_name("../payload"));
        assert!(!valid_apk_package_name("/tmp/payload.apk"));
        assert!(!valid_apk_package_name("payload.apk"));
    }

    #[test]
    fn control_chars_detected() {
        assert!(has_control_char("http://evil\nrepository=http://also-evil"));
        assert!(has_control_char("http://example.org/\r"));
        assert!(!has_control_char(
            "https://repo-default.voidlinux.org/current"
        ));
        assert!(!has_control_char(""));
    }
}
