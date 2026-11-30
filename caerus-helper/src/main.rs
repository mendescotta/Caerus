#[path = "../../shared/progress.rs"]
mod progress;

use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::io::AsRawFd;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;

fn assert_root() {
    let uid = unsafe { libc_getuid() };
    if uid != 0 {
        eprintln!("caerus-helper: must run as root");
        std::process::exit(1);
    }
}

extern "C" {
    #[link_name = "getuid"]
    fn libc_getuid() -> u32;
    #[link_name = "flock"]
    fn libc_flock(fd: i32, operation: i32) -> i32;
}

const LOCK_EX: i32 = 2;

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

    let (tx, rx) = mpsc::channel::<String>();

    let tx_out = tx.clone();
    let out_handle = thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx_out.send(line).is_err() {
                break;
            }
        }
    });
    let tx_err = tx;
    let err_handle = thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if tx_err.send(line).is_err() {
                break;
            }
        }
    });

    for line in rx {
        println!("LOG {line}");
        if let Some(event) = progress::observe(&line) {
            reply(&event.encode());
        }
        let _ = io::stdout().flush();
    }

    let _ = out_handle.join();
    let _ = err_handle.join();

    child.wait().map_or(None, |status| status.code())
}

fn uses_apk() -> bool {
    std::fs::read_to_string("/etc/os-release")
        .ok()
        .is_some_and(|release| is_apk_os(&release))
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

fn argv_for_flatpak<'a>(verb: &str, rest: &'a str) -> Option<Vec<&'a str>> {
    if matches!(
        verb,
        "FLATPAK_INSTALL" | "FLATPAK_UPDATE" | "FLATPAK_REMOVE"
    ) && !valid_flatpak_ref(rest)
    {
        return None;
    }
    Some(match verb {
        "FLATPAK_INSTALL" => vec![
            "flatpak",
            "install",
            "--system",
            "-y",
            "--noninteractive",
            "--",
            rest,
        ],
        "FLATPAK_UPDATE" => vec![
            "flatpak",
            "update",
            "--system",
            "-y",
            "--noninteractive",
            "--",
            rest,
        ],
        "FLATPAK_REMOVE" => vec![
            "flatpak",
            "uninstall",
            "--system",
            "-y",
            "--noninteractive",
            "--",
            rest,
        ],
        "FLATPAK_REMOTE_ADD" => {
            let (name, url) = rest.split_once(' ')?;
            if !valid_flatpak_remote_name(name) || !valid_repo_url(url) {
                return None;
            }
            vec![
                "flatpak",
                "remote-add",
                "--system",
                "--if-not-exists",
                "--",
                name,
                url,
            ]
        }
        "FLATPAK_REMOTE_REMOVE" => {
            if !valid_flatpak_remote_name(rest) {
                return None;
            }
            vec!["flatpak", "remote-delete", "--system", "--", rest]
        }
        _ => return None,
    })
}

/// A Flatpak application ref or ID: starts with an ASCII alphanumeric, and
/// otherwise restricted to ASCII alphanumerics plus `._-/`, so it can never
/// contain a URL scheme (no `:`), a leading `-` (so flatpak never reads it
/// as an option), or whitespace. Control characters are already rejected
/// for every line in `main`'s read loop.
///
/// This also rules out the arguments `flatpak install` sniffs by content
/// rather than by `--` position: a path ending in `.flatpak` (bundle), a
/// URL ending in `.flatpakref`, or an `oci:`/`oci-archive:`/`docker://`
/// reference — all of which the charset above already excludes via `:`,
/// but the suffix checks are kept as a defence-in-depth belt-and-suspenders.
/// Valid: `org.example.App`, `app/org.example.App/x86_64/stable`.
fn valid_flatpak_ref(value: &str) -> bool {
    value.len() <= 255
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
        && !value.ends_with(".flatpak")
        && !value.ends_with(".flatpakref")
}

/// A Flatpak remote name: a `valid_flatpak_ref` with no path separator,
/// since remote names are never hierarchical.
fn valid_flatpak_remote_name(value: &str) -> bool {
    valid_flatpak_ref(value) && !value.contains('/')
}

fn handle_flatpak(verb: &str, rest: &str) -> bool {
    let Some(argv) = argv_for_flatpak(verb, rest) else {
        return false;
    };
    if rest.is_empty() {
        reply("ERROR no argument specified");
        return true;
    }
    respond_ok_or(run_command(&argv) == Some(0), "flatpak operation failed");
    true
}

fn run_pkg_command(verb: &str, pkgs: &[String], err_msg: &str) {
    if uses_apk() && pkgs.iter().any(|name| !valid_apk_package_name(name)) {
        respond_ok_or(false, "invalid APK package name");
        return;
    }
    let base = if uses_apk() {
        apk_argv_for(verb)
    } else {
        argv_for(verb)
    };
    let Some(base) = base else {
        if uses_apk() {
            respond_ok_or(false, "operation is not supported by the APK backend");
            return;
        }
        eprintln!("caerus-helper: unknown verb: {verb}");
        respond_ok_or(false, err_msg);
        return;
    };
    let mut argv: Vec<&str> = base.to_vec();
    argv.extend(pkgs.iter().map(String::as_str));
    let code = run_command(&argv);
    respond_ok_or(code == Some(0), err_msg);
}

fn respond_ok_or(success: bool, err_msg: &str) {
    reply(&progress::Event::Finished(success).encode());
    if success {
        println!("OK");
    } else {
        println!("ERROR {err_msg}");
    }
    let _ = io::stdout().flush();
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
    if unsafe { libc_flock(file.as_raw_fd(), LOCK_EX) } != 0 {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(file)
}

fn repo_dir_lock(dir: &str) -> Result<std::fs::File, String> {
    // Serialize each repository operation from discovery through override creation.
    open_locked(&std::path::Path::new(dir).join(".caerus.lock"))
}

fn valid_repo_url(url: &str) -> bool {
    !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && ["https://", "http://", "ftp://", "file://", "/"]
            .iter()
            .any(|scheme| url.starts_with(scheme))
}

fn add_repo(url: &str) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing to add a repository URL with control characters".to_string());
    }
    if !valid_repo_url(url) {
        return Err("repository must be an http(s)/ftp/file URL or an absolute path".to_string());
    }
    let _repo_lock = repo_dir_lock(ETC_XBPS_D)?;
    let mut file = open_locked(std::path::Path::new(MANAGED_REPO_CONF))?;
    let mut existing = String::new();
    file.read_to_string(&mut existing)
        .map_err(|e| e.to_string())?;
    let line = format!("repository={url}");
    if existing.lines().any(|l| l == line) {
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&line);
    updated.push('\n');
    file.set_len(0).map_err(|e| e.to_string())?;
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    file.write_all(updated.as_bytes())
        .map_err(|e| e.to_string())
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

fn open_locked_existing(path: &std::path::Path) -> Option<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .ok()?;
    (unsafe { libc_flock(file.as_raw_fd(), LOCK_EX) } == 0).then_some(file)
}

fn rewrite_conf(
    path: &std::path::Path,
    map: impl Fn(&str) -> Option<String>,
) -> Result<bool, String> {
    use std::fmt::Write as _;
    let Some(mut file) = open_locked_existing(path) else {
        return Ok(false);
    };
    let mut existing = String::new();
    file.read_to_string(&mut existing)
        .map_err(|e| e.to_string())?;
    let mut hit = false;
    let mut updated = String::new();
    for l in existing.lines() {
        match map(l) {
            Some(replacement) => {
                hit = true;
                if !replacement.is_empty() {
                    let _ = writeln!(updated, "{replacement}");
                }
            }
            None => {
                let _ = writeln!(updated, "{l}");
            }
        }
    }
    if hit {
        file.set_len(0).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        file.write_all(updated.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(hit)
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
    for path in conf_paths(etc_dir)? {
        let contents =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !rewrite_repo_lines(&contents, url, enable).1 {
            continue;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: `file` is live for this call; flock borrows its fd and does not take ownership.
        if unsafe { libc_flock(file.as_raw_fd(), LOCK_EX) } != 0 {
            return Err(format!(
                "{}: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        let mut contents = String::new();
        file.read_to_string(&mut contents)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let (updated, hit) = rewrite_repo_lines(&contents, url, enable);
        if hit {
            file.set_len(0).map_err(|e| e.to_string())?;
            file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
            file.write_all(updated.as_bytes())
                .map_err(|e| e.to_string())?;
        }
    }
    if enable {
        return Ok(());
    }

    for path in conf_paths(vendor_dir)? {
        let contents =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let (copy, hit) = rewrite_repo_lines(&contents, url, false);
        if !hit {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = std::path::Path::new(etc_dir).join(name);
        // An /etc file shadows its vendor counterpart even when it contains no
        // matching repository. Never truncate or replace that user override.
        if target.exists() {
            continue;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
        {
            Ok(mut file) => {
                // SAFETY: `file` is live for this call; flock borrows its fd and does not take ownership.
                if unsafe { libc_flock(file.as_raw_fd(), LOCK_EX) } != 0 {
                    return Err(format!(
                        "{}: {}",
                        target.display(),
                        io::Error::last_os_error()
                    ));
                }
                file.write_all(copy.as_bytes()).map_err(|e| e.to_string())?;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                // The path appeared after the shadow check. Treat it as a local
                // override and only rewrite matching repository lines there.
                let mut file = open_locked_existing(&target)
                    .ok_or_else(|| format!("{}: override could not be opened", target.display()))?;
                let mut contents = String::new();
                file.read_to_string(&mut contents)
                    .map_err(|e| format!("{}: {e}", target.display()))?;
                let (updated, hit) = rewrite_repo_lines(&contents, url, false);
                if hit {
                    file.set_len(0).map_err(|e| e.to_string())?;
                    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
                    file.write_all(updated.as_bytes())
                        .map_err(|e| e.to_string())?;
                }
            }
            Err(error) => return Err(format!("{}: {error}", target.display())),
        }
    }
    Ok(())
}

fn remove_repo(url: &str) -> Result<(), String> {
    if has_control_char(url) {
        return Err("refusing to remove a repository URL with control characters".to_string());
    }
    remove_repo_in_dir(url, ETC_XBPS_D)
}

fn remove_repo_in_dir(url: &str, etc_dir: &str) -> Result<(), String> {
    let _repo_lock = repo_dir_lock(etc_dir)?;
    for path in conf_paths(etc_dir)? {
        rewrite_conf(&path, |line| {
            repo_line_state(line, url).map(|_| String::new())
        })?;
    }
    Ok(())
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
    (
        "ORPHANS",
        &["xbps-remove", "-y", "-o"],
        "orphan removal failed",
    ),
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
                println!("LOG {line}");
                let _ = io::stdout().flush();
            }
            KeyMsg::Prompt => {
                let ok = consume_fingerprint(&mut seen, fingerprint);
                if !ok {
                    mismatch = true;
                    println!("LOG refusing to import a key whose fingerprint is not {fingerprint}");
                    let _ = io::stdout().flush();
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

fn reply(line: &str) {
    println!("{line}");
    let _ = io::stdout().flush();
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
    if uses_apk() {
        reply("ERROR repository editing is not supported by the APK backend");
        return true;
    }
    let url = url.trim();
    if url.is_empty() {
        reply("ERROR no url specified");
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
        "ALTERNATIVE" => handle_alternative(rest),
        "SYNC_TRUST" if uses_apk() => {
            reply("ERROR repository key pinning is not supported by the APK backend");
        }
        "SYNC_TRUST" => handle_sync_trust(rest),
        _ if handle_flatpak(verb, rest) => {}
        _ if handle_repo(verb, rest) => {}
        _ => reply(&format!("ERROR unknown command: {line}")),
    }
}

fn main() {
    assert_root();

    reply("READY");

    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim_end();

        if line == "QUIT" {
            reply("OK");
            break;
        }
        let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
        if has_control_char(line) {
            reply("ERROR command contains control characters");
            continue;
        }
        let event = progress::Event::Command {
            verb: verb.into(),
            names: split_pkgnames(rest),
        }
        .encode();
        debug_assert!(progress::Event::parse(&event).is_some());
        reply(&event);
        handle_line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RepoFixture(std::path::PathBuf);

    impl RepoFixture {
        fn new() -> Self {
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

        fn etc(&self) -> std::path::PathBuf {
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
            argv_for_flatpak("FLATPAK_INSTALL", "org.example.App"),
            Some(vec![
                "flatpak",
                "install",
                "--system",
                "-y",
                "--noninteractive",
                "--",
                "org.example.App"
            ])
        );
        assert_eq!(
            argv_for_flatpak("FLATPAK_UPDATE", "org.example.App"),
            Some(vec![
                "flatpak",
                "update",
                "--system",
                "-y",
                "--noninteractive",
                "--",
                "org.example.App"
            ])
        );
        assert_eq!(
            argv_for_flatpak("FLATPAK_REMOVE", "org.example.App"),
            Some(vec![
                "flatpak",
                "uninstall",
                "--system",
                "-y",
                "--noninteractive",
                "--",
                "org.example.App"
            ])
        );
        assert_eq!(
            argv_for_flatpak(
                "FLATPAK_REMOTE_ADD",
                "flathub https://flathub.org/repo/flathub.flatpakrepo"
            ),
            Some(vec![
                "flatpak",
                "remote-add",
                "--system",
                "--if-not-exists",
                "--",
                "flathub",
                "https://flathub.org/repo/flathub.flatpakrepo"
            ])
        );
        assert_eq!(
            argv_for_flatpak("FLATPAK_REMOTE_REMOVE", "flathub"),
            Some(vec![
                "flatpak",
                "remote-delete",
                "--system",
                "--",
                "flathub"
            ])
        );
        assert_eq!(argv_for_flatpak("NOT_A_REAL_VERB", "x"), None);
    }

    #[test]
    fn flatpak_verbs_reject_option_like_or_malformed_arguments() {
        // A ref/remote name starting with '-' must never reach `flatpak` as
        // a positional argument, where it could be read as an option.
        assert_eq!(argv_for_flatpak("FLATPAK_INSTALL", "-rf"), None);
        assert_eq!(argv_for_flatpak("FLATPAK_UPDATE", "-y"), None);
        assert_eq!(argv_for_flatpak("FLATPAK_REMOVE", "--system"), None);
        assert_eq!(argv_for_flatpak("FLATPAK_REMOTE_REMOVE", "-rf"), None);
        assert_eq!(
            argv_for_flatpak("FLATPAK_REMOTE_ADD", "-rf https://flathub.org/x"),
            None
        );
        // A remote-add URL must use a scheme `valid_repo_url` accepts, same
        // as XBPS repository URLs.
        assert_eq!(
            argv_for_flatpak("FLATPAK_REMOTE_ADD", "flathub javascript:alert(1)"),
            None
        );
        assert_eq!(argv_for_flatpak("FLATPAK_INSTALL", ""), None);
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
    fn flatpak_refs_reject_bundles_and_url_schemes() {
        assert!(valid_flatpak_ref("org.example.App"));
        assert!(valid_flatpak_ref("app/org.example.App/x86_64/stable"));
        assert!(!valid_flatpak_ref("/tmp/x.flatpak"));
        assert!(!valid_flatpak_ref("x.flatpakref"));
        assert!(!valid_flatpak_ref("https://host/x.flatpakref"));
        assert!(!valid_flatpak_ref("docker://x"));
        assert!(!valid_flatpak_ref("oci:x"));
        assert!(!valid_flatpak_ref("oci-archive:x"));
        assert!(!valid_flatpak_ref("-x"));
        assert!(!valid_flatpak_ref(""));
        assert!(!valid_flatpak_ref("../payload"));
    }

    #[test]
    fn flatpak_remote_names_reject_path_separators() {
        assert!(valid_flatpak_remote_name("flathub"));
        assert!(!valid_flatpak_remote_name("app/org.example.App"));
        assert!(!valid_flatpak_remote_name("docker://x"));
        assert!(!valid_flatpak_remote_name("-x"));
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
