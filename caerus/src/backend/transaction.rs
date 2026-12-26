use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TxnState {
    NotRunning,
    Spawning,
    Busy,
    Idle,
}

type LogCb = Rc<dyn Fn(&str)>;
type LogCbs = RefCell<Vec<(u64, LogCb)>>;
type DisconnectedCb = Rc<dyn Fn(DisconnectReason)>;
type DisconnectedCbs = RefCell<Vec<(u64, DisconnectedCb)>>;

struct Batch {
    commands: VecDeque<String>,
    on_finished: Option<Box<dyn FnOnce(bool)>>,
}

impl Batch {
    fn finish(mut self, success: bool) {
        if let Some(cb) = self.on_finished.take() {
            cb(success);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DisconnectReason {
    Expected,
    Unexpected,
    AuthFailed,
}

struct Inner {
    #[cfg(test)]
    fixture_paths: RefCell<Option<(PathBuf, PathBuf)>>,
    stdin: RefCell<Option<ChildStdin>>,
    line_rx: RefCell<Option<mpsc::Receiver<String>>>,
    batches: RefCell<VecDeque<Batch>>,
    state: Cell<TxnState>,
    intentional_quit: Cell<bool>,
    backend_matches: Cell<bool>,
    reviewed_supported: Cell<bool>,
    idle_timeout_id: RefCell<Option<glib::SourceId>>,

    next_listener_id: Cell<u64>,
    on_log: LogCbs,
    on_disconnected: DisconnectedCbs,
}

#[derive(Clone)]
pub struct Transaction {
    inner: Rc<Inner>,
}

/// Whether any command of a batch can write the native package database. The
/// configuration-file verbs only touch files under `/etc` and the Flatpak
/// verbs only touch Flatpak installations, so neither takes the guard.
fn batch_touches_package_database(commands: &[String]) -> bool {
    commands.iter().any(|command| {
        let verb = command.split(' ').next().unwrap_or_default();
        !verb.starts_with("CONFNEW_") && !verb.starts_with("FLATPAK_")
    })
}

impl Default for Transaction {
    fn default() -> Self {
        Self::new()
    }
}

impl Transaction {
    pub fn new() -> Self {
        let txn = Self::without_poll();
        {
            let weak = Rc::downgrade(&txn.inner);
            glib::source::timeout_add_local(Duration::from_millis(20), move || {
                let Some(inner) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                let t = Self { inner };
                t.poll_lines();
                glib::ControlFlow::Continue
            });
        }
        txn
    }

    fn without_poll() -> Self {
        let inner = Rc::new(Inner {
            #[cfg(test)]
            fixture_paths: RefCell::new(None),
            stdin: RefCell::new(None),
            line_rx: RefCell::new(None),
            batches: RefCell::new(VecDeque::new()),
            state: Cell::new(TxnState::NotRunning),
            intentional_quit: Cell::new(false),
            backend_matches: Cell::new(false),
            reviewed_supported: Cell::new(false),
            idle_timeout_id: RefCell::new(None),
            next_listener_id: Cell::new(0),
            on_log: RefCell::new(Vec::new()),
            on_disconnected: RefCell::new(Vec::new()),
        });

        Self { inner }
    }

    #[cfg(test)]
    pub(crate) fn with_fixture(launcher: PathBuf, helper: PathBuf) -> Self {
        let txn = Self::new();
        *txn.inner.fixture_paths.borrow_mut() = Some((launcher, helper));
        txn
    }

    fn next_id(&self) -> u64 {
        let id = self.inner.next_listener_id.get();
        self.inner.next_listener_id.set(id + 1);
        id
    }

    pub fn connect_log(&self, f: impl Fn(&str) + 'static) -> u64 {
        let id = self.next_id();
        self.inner.on_log.borrow_mut().push((id, Rc::new(f)));
        id
    }
    pub fn disconnect_log(&self, id: u64) {
        self.inner.on_log.borrow_mut().retain(|(i, _)| *i != id);
    }

    pub fn connect_disconnected(&self, f: impl Fn(DisconnectReason) + 'static) -> u64 {
        let id = self.next_id();
        self.inner
            .on_disconnected
            .borrow_mut()
            .push((id, Rc::new(f)));
        id
    }
    pub fn disconnect_disconnected(&self, id: u64) {
        self.inner
            .on_disconnected
            .borrow_mut()
            .retain(|(i, _)| *i != id);
    }

    fn emit_log(&self, line: &str) {
        let cbs: Vec<LogCb> = self
            .inner
            .on_log
            .borrow()
            .iter()
            .map(|(_, f)| f.clone())
            .collect();
        for cb in cbs {
            cb(line);
        }
    }
    fn emit_disconnected(&self, reason: DisconnectReason) {
        let cbs: Vec<DisconnectedCb> = self
            .inner
            .on_disconnected
            .borrow()
            .iter()
            .map(|(_, f)| f.clone())
            .collect();
        for cb in cbs {
            cb(reason);
        }
    }

    pub fn run_batch(&self, commands: Vec<String>, on_finished: impl FnOnce(bool) + 'static) {
        if commands.iter().any(|command| !command_is_safe(command)) {
            self.emit_log("ERROR refusing malformed batch (contains control characters)");
            on_finished(false);
            return;
        }
        if commands.is_empty() {
            on_finished(true);
            return;
        }
        // A helper batch that writes the native package database is a
        // Caerus-run transaction: the watcher must not mistake its writes for
        // outside changes. Configuration-file and Flatpak-only batches never
        // touch it, so a pending external change must survive them.
        let txn = batch_touches_package_database(&commands)
            .then(crate::backend::db_watch::TxnGuard::begin);
        let on_finished = move |ok: bool| {
            drop(txn);
            on_finished(ok);
        };
        self.inner.batches.borrow_mut().push_back(Batch {
            commands: commands.into(),
            on_finished: Some(Box::new(on_finished)),
        });

        match self.inner.state.get() {
            TxnState::NotRunning => {
                self.inner.state.set(TxnState::Spawning);
                if !self.spawn_helper() {
                    self.inner.state.set(TxnState::NotRunning);
                    self.fail_all_batches();
                }
            }
            TxnState::Spawning | TxnState::Busy => {}
            TxnState::Idle => {
                self.cancel_idle_timer();
                self.send_next_command();
            }
        }
    }

    fn fail_all_batches(&self) {
        let batches = std::mem::take(&mut *self.inner.batches.borrow_mut());
        for batch in batches {
            batch.finish(false);
        }
    }

    pub fn shutdown(&self) {
        if self.inner.state.get() == TxnState::NotRunning {
            return;
        }
        self.initiate_shutdown(None);
    }

    /// Development mode: a checkout or `install.sh --user` run from the build
    /// tree, where the helper sits beside the binary instead of in /usr. Debug
    /// builds are always in it; a release build must be told with
    /// `CAERUS_DEV=1`, so an installed GUI never goes looking for a helper
    /// next to itself, in `PATH` or in the environment.
    fn dev_mode() -> bool {
        cfg!(debug_assertions) || std::env::var_os("CAERUS_DEV").is_some_and(|v| v == "1")
    }

    fn find_helper_path() -> Option<PathBuf> {
        const INSTALL_PATH: &str = "/usr/libexec/caerus-helper";

        // Development mode (explicit, or a debug build) lets a stated
        // override win, so tests and checkouts can point at their own helper
        // even on a machine that also has one installed. It may be owned by
        // the current user.
        if Self::dev_mode() {
            if let Ok(over) = std::env::var("CAERUS_HELPER_PATH") {
                let p = PathBuf::from(&over);
                if is_executable(&p) && helper_is_trusted(&p, true) {
                    return Some(p);
                }
            }
        }

        // The installed helper is the one the polkit action names. It must be
        // root-owned end to end.
        let p = PathBuf::from(INSTALL_PATH);
        if is_executable(&p) && helper_is_trusted(&p, false) {
            return Some(p);
        }
        if !Self::dev_mode() {
            return None;
        }

        if let Ok(self_exe) = std::fs::read_link("/proc/self/exe") {
            if let Some(dir) = self_exe.parent() {
                let candidate = dir.join("caerus-helper");
                if is_executable(&candidate) && helper_is_trusted(&candidate, true) {
                    return Some(candidate);
                }
            }
        }

        which("caerus-helper").filter(|p| helper_is_trusted(p, false))
    }

    /// `pkexec` at its fixed system location. In development mode a `pkexec`
    /// found in `PATH` comes first, which is how tests substitute a launcher.
    fn find_pkexec_path() -> Option<PathBuf> {
        if Self::dev_mode() {
            if let Some(found) = which("pkexec") {
                return Some(found);
            }
        }
        let fixed = PathBuf::from("/usr/bin/pkexec");
        (is_executable(&fixed) && helper_is_trusted(&fixed, false)).then_some(fixed)
    }

    fn launch_paths(&self) -> Result<(PathBuf, PathBuf), &'static str> {
        #[cfg(test)]
        if let Some(paths) = self.inner.fixture_paths.borrow().as_ref() {
            return Ok(paths.clone());
        }
        let helper_path = Self::find_helper_path().ok_or("ERROR caerus-helper not found")?;
        // Hand pkexec the resolved path that was checked.
        let helper_path = std::fs::canonicalize(&helper_path).unwrap_or(helper_path);
        let launcher = Self::find_pkexec_path().ok_or("ERROR pkexec not found")?;
        Ok((launcher, helper_path))
    }

    fn spawn_helper(&self) -> bool {
        let (pkexec_path, helper_path) = match self.launch_paths() {
            Ok(paths) => paths,
            Err(message) => {
                self.emit_log(message);
                return false;
            }
        };

        let mut cmd = Command::new(&pkexec_path);
        cmd.arg(&helper_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                self.emit_log(&format!("ERROR failed to launch helper: {e}"));
                return false;
            }
        };

        let Some(stdin) = child.stdin.take() else {
            self.emit_log("ERROR helper stdin was not piped");
            return false;
        };
        let Some(stdout) = child.stdout.take() else {
            self.emit_log("ERROR helper stdout was not piped");
            return false;
        };
        let Some(stderr) = child.stderr.take() else {
            self.emit_log("ERROR helper stderr was not piped");
            return false;
        };

        // `Builder::spawn`, not `thread::spawn`, throughout: `spawn_helper`
        // runs on a GTK action callback (starting a transaction), where a
        // panic from OS thread-creation refusal would unwind across the C
        // call boundary. Each failure here is handled the same way a
        // failure to spawn the helper process itself is, just above.
        let (line_tx, line_rx) = mpsc::sync_channel::<String>(4096);
        let tx_out = line_tx.clone();
        let out_handle = match thread::Builder::new().spawn(move || {
            for_each_line_lossy(stdout, |line| tx_out.send(line).is_ok());
        }) {
            Ok(handle) => handle,
            Err(e) => {
                self.emit_log(&format!("ERROR could not start helper reader thread: {e}"));
                // `child` runs as root through pkexec, so this process
                // can't signal it — `kill()` fails and `wait()` would
                // then block forever. The helper only exits on stdin EOF,
                // so that has to happen first.
                drop(stdin);
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        };
        let tx_err = line_tx;
        let err_handle = match thread::Builder::new().spawn(move || {
            // Authentication/helper diagnostics are never protocol messages.
            for_each_line_lossy(stderr, |line| tx_err.send(diagnostic_line(&line)).is_ok());
        }) {
            Ok(handle) => handle,
            Err(e) => {
                self.emit_log(&format!("ERROR could not start helper reader thread: {e}"));
                // Same ordering as above: the helper exits on stdin EOF,
                // not on a signal this unprivileged process can send it.
                drop(stdin);
                drop(line_rx);
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                return false;
            }
        };
        if thread::Builder::new()
            .spawn(move || {
                let _ = out_handle.join();
                let _ = err_handle.join();
                let _ = child.wait();
            })
            .is_err()
        {
            self.emit_log("ERROR could not start helper reaper thread");
            // The reader threads keep running and exit on their own once
            // the helper's pipes close; there's no reaper thread to join
            // them from here without spawning another one, so just leave
            // them to finish in the background.
            return false;
        }

        *self.inner.stdin.borrow_mut() = Some(stdin);
        *self.inner.line_rx.borrow_mut() = Some(line_rx);
        self.inner.intentional_quit.set(false);
        true
    }

    fn poll_lines(&self) {
        let mut disconnected = false;
        for _ in 0..MAX_LINES_PER_POLL {
            let line = {
                let rx_ref = self.inner.line_rx.borrow();
                match rx_ref.as_ref() {
                    None => break,
                    Some(rx) => match rx.try_recv() {
                        Ok(l) => Some(l),
                        Err(mpsc::TryRecvError::Empty) => None,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            disconnected = true;
                            None
                        }
                    },
                }
            };
            match line {
                Some(l) => self.handle_line(&l),
                None => break,
            }
        }
        if disconnected {
            self.handle_disconnect();
        }
    }

    fn write_line(&self, line: &str) {
        if let Some(stdin) = self.inner.stdin.borrow_mut().as_mut() {
            let full = format!("{line}\n");
            if let Err(e) = stdin.write_all(full.as_bytes()) {
                self.emit_log(&format!("write error: {e}"));
            }
        }
    }

    fn send_next_command(&self) {
        loop {
            enum Step {
                Send(String),
                Completed(Batch),
                QueueEmpty,
            }
            let step = {
                let mut batches = self.inner.batches.borrow_mut();
                match batches.front_mut() {
                    None => Step::QueueEmpty,
                    Some(front) => match front.commands.pop_front() {
                        Some(cmd) => Step::Send(cmd),
                        None => match batches.pop_front() {
                            Some(b) => Step::Completed(b),
                            None => Step::QueueEmpty,
                        },
                    },
                }
            };
            match step {
                Step::Send(cmd) => {
                    let requirements = CommandRequirements::for_line(&cmd);
                    let refusal = match requirements {
                        CommandRequirements::Native | CommandRequirements::Reviewed
                            if !self.inner.backend_matches.get() =>
                        {
                            Some(concat!(
                                "ERROR Could not verify the helper's native backend. ",
                                "Install the Caerus helper that matches this build.",
                            ))
                        }
                        CommandRequirements::Reviewed if !self.inner.reviewed_supported.get() => {
                            Some("ERROR Update the installed helper to verify reviewed transactions.")
                        }
                        _ => None,
                    };
                    if let Some(reason) = refusal {
                        self.emit_log(reason);
                        // Close stdin to terminate the helper without sending any command.
                        self.inner.intentional_quit.set(true);
                        self.handle_disconnect();
                        return;
                    }
                    self.inner.state.set(TxnState::Busy);
                    self.write_line(&cmd);
                    return;
                }
                Step::Completed(batch) => batch.finish(true),
                Step::QueueEmpty => {
                    self.inner.state.set(TxnState::Idle);
                    self.start_idle_timer();
                    return;
                }
            }
        }
    }

    fn handle_line(&self, line: &str) {
        self.emit_log(line);

        if self.inner.intentional_quit.get() {
            return;
        }

        if self.inner.state.get() == TxnState::Spawning
            && (line == "READY" || line.starts_with("READY "))
        {
            let mut backends = line
                .split_ascii_whitespace()
                .filter_map(|word| word.strip_prefix("backend="));
            self.inner
                .backend_matches
                .set(backends.next() == Some(EXPECTED_BACKEND) && backends.next().is_none());
            self.inner.reviewed_supported.set(
                line.split_ascii_whitespace()
                    .any(|token| token == "reviewed=1"),
            );
            self.send_next_command();
            return;
        }
        if self.inner.state.get() != TxnState::Busy {
            return;
        }
        if line == "OK" {
            self.send_next_command();
            return;
        }
        if line.starts_with("ERROR") {
            let failed = self.inner.batches.borrow_mut().pop_front();
            if let Some(batch) = failed {
                batch.finish(false);
            }
            self.send_next_command();
        }
    }

    fn handle_disconnect(&self) {
        if self.inner.state.get() == TxnState::NotRunning {
            return;
        }
        let expected = self.inner.intentional_quit.get();
        let never_authenticated = self.inner.state.get() == TxnState::Spawning;

        *self.inner.stdin.borrow_mut() = None;
        *self.inner.line_rx.borrow_mut() = None;
        self.cancel_idle_timer();

        self.inner.state.set(TxnState::NotRunning);
        self.inner.intentional_quit.set(false);
        self.inner.backend_matches.set(false);
        self.inner.reviewed_supported.set(false);

        let reason = if expected {
            DisconnectReason::Expected
        } else if never_authenticated {
            DisconnectReason::AuthFailed
        } else {
            DisconnectReason::Unexpected
        };
        self.emit_disconnected(reason);

        self.fail_all_batches();
    }

    fn initiate_shutdown(&self, reason_log: Option<&str>) {
        self.inner.intentional_quit.set(true);
        if let Some(r) = reason_log {
            self.emit_log(r);
        }
        self.write_line("QUIT");
        self.handle_disconnect();
    }

    fn start_idle_timer(&self) {
        self.cancel_idle_timer();
        let weak = Rc::downgrade(&self.inner);
        let id = glib::source::timeout_add_local_once(IDLE_TIMEOUT, move || {
            let Some(inner) = weak.upgrade() else { return };
            *inner.idle_timeout_id.borrow_mut() = None;
            let txn = Self { inner };
            txn.initiate_shutdown(Some(
                "Session idle — re-authentication will be required for the next action.",
            ));
        });
        *self.inner.idle_timeout_id.borrow_mut() = Some(id);
    }

    fn cancel_idle_timer(&self) {
        if let Some(id) = self.inner.idle_timeout_id.borrow_mut().take() {
            id.remove();
        }
    }
}

enum CommandRequirements {
    Flatpak,
    Native,
    Reviewed,
}

impl CommandRequirements {
    fn for_line(line: &str) -> Self {
        let mut words = line.split(' ');
        let verb = words.next().unwrap_or_default();
        if words.any(|word| word == "@EXPECT") {
            return Self::Reviewed;
        }
        match verb {
            "FLATPAK_INSTALL"
            | "FLATPAK_UPDATE"
            | "FLATPAK_REMOVE"
            | "FLATPAK_REMOTE_ADD"
            | "FLATPAK_REMOTE_REMOVE" => Self::Flatpak,
            // A new helper command requires native identification by default.
            _ => Self::Native,
        }
    }
}

/// The package manager this build drives; the helper must report the same.
const EXPECTED_BACKEND: &str = if cfg!(feature = "apk") { "apk" } else { "xbps" };

/// Longest line read from the helper; oversized records are discarded.
const MAX_LINE_BYTES: usize = 64 * 1024;
/// Lines handled per GTK poll, so a flood cannot starve the main loop.
const MAX_LINES_PER_POLL: usize = 256;

/// Calls `f` for each line of `reader` until EOF or `f` returns `false`,
/// replacing invalid UTF-8 instead of ending the stream at the first bad line.
fn for_each_line_lossy(reader: impl std::io::Read, mut f: impl FnMut(String) -> bool) {
    use std::io::{BufRead, Read};
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64);
        match limited.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if buf.len() == MAX_LINE_BYTES && !buf.ends_with(b"\n") {
            // Discard the rest of this physical record. A continuation of a
            // LOG record can never become a separate protocol response.
            if reader.skip_until(b'\n').is_err() {
                return;
            }
            if !f("LOG Oversized helper record omitted".into()) {
                return;
            }
            continue;
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if !f(String::from_utf8_lossy(&buf).into_owned()) {
            return;
        }
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0))
}

fn which(program: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Whether `path` may be run as root through pkexec.
///
/// The file and every ancestor directory must be owned by root (or by the
/// current user when `allow_user_owned`, for development builds) and must not
/// be group/world-writable. A writable directory is tolerated only when it is
/// sticky (e.g. `/tmp`), which stops other users replacing our entries.
fn owner_is_trusted(owner: u32, current_user: u32, allow_user_owned: bool) -> bool {
    owner == 0 || (allow_user_owned && owner == current_user)
}

fn helper_is_trusted(path: &Path, allow_user_owned: bool) -> bool {
    // Unreadable IDs trust only root-owned helpers.
    let current_user = crate::backend::user::effective_id().unwrap_or(0);
    helper_is_trusted_under(path, Path::new("/"), current_user, allow_user_owned)
}

fn helper_is_trusted_under(
    path: &Path,
    root: &Path,
    current_user: u32,
    allow_user_owned: bool,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(resolved) = std::fs::canonicalize(path) else {
        return false;
    };
    if !resolved.starts_with(root) {
        return false;
    }
    let trusted_owner =
        |m: &std::fs::Metadata| owner_is_trusted(m.uid(), current_user, allow_user_owned);
    let Ok(file) = std::fs::metadata(&resolved) else {
        return false;
    };
    if !file.is_file() || !trusted_owner(&file) || file.mode() & 0o022 != 0 {
        return false;
    }
    resolved
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .all(|dir| {
            std::fs::metadata(dir).is_ok_and(|m| {
                trusted_owner(&m) && (m.mode() & 0o022 == 0 || m.mode() & 0o1000 != 0)
            })
        })
}

fn command_is_safe(command: &str) -> bool {
    !command.chars().any(char::is_control)
}

fn diagnostic_line(line: &str) -> String {
    format!("LOG {line}")
}

impl crate::backend::session::Session for Transaction {
    fn connect_log(&self, f: Box<dyn Fn(&str)>) -> u64 {
        self.connect_log(f)
    }
    fn disconnect_log(&self, id: u64) {
        self.disconnect_log(id);
    }
    fn connect_disconnected(&self, f: Box<dyn Fn(DisconnectReason)>) -> u64 {
        self.connect_disconnected(f)
    }
    fn disconnect_disconnected(&self, id: u64) {
        self.disconnect_disconnected(id);
    }
    fn run_batch(&self, commands: Vec<String>, on_finished: Box<dyn FnOnce(bool)>) {
        self.run_batch(commands, on_finished);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    #[test]
    fn configuration_file_batches_do_not_suppress_database_events() {
        let confnew = |v: &str| format!("{v} /etc/a.conf.new-1_1 1:2:3:4:5");
        assert!(!batch_touches_package_database(&[confnew(
            "CONFNEW_DISCARD"
        )]));
        assert!(!batch_touches_package_database(&[
            confnew("CONFNEW_ACCEPT"),
            confnew("CONFNEW_DISCARD")
        ]));
        assert!(batch_touches_package_database(&[
            "INSTALL hello".to_string()
        ]));
        assert!(batch_touches_package_database(&[
            confnew("CONFNEW_ACCEPT"),
            "REMOVE hello".to_string()
        ]));
    }

    #[test]
    fn flatpak_only_batches_leave_pending_database_events_intact() {
        use crate::backend::db_watch::{txn_activity, ChangeTracker, Step};
        let flatpak = |v: &str| format!("{v} flathub org.example.App");
        assert!(!batch_touches_package_database(&[flatpak(
            "FLATPAK_INSTALL"
        )]));
        assert!(!batch_touches_package_database(&[
            flatpak("FLATPAK_UPDATE"),
            flatpak("FLATPAK_REMOVE"),
            "FLATPAK_REMOTE_ADD flathub https://example.org/f.flatpakrepo".to_string(),
        ]));
        assert!(batch_touches_package_database(&[
            flatpak("FLATPAK_UPDATE"),
            "UPDATE hello".to_string()
        ]));

        let tracker = ChangeTracker::default();
        let activity = txn_activity();
        assert!(tracker.on_event(0, &activity));
        let txn = Transaction::without_poll();
        // Busy: the batch is queued without spawning a helper.
        txn.inner.state.set(TxnState::Busy);
        txn.run_batch(vec![flatpak("FLATPAK_UPDATE")], |_| {});
        assert!(!activity.running());
        assert_eq!(activity.last_end(), None);
        assert_eq!(tracker.step(60_000, &activity, false), Step::Reload);
    }

    #[test]
    fn stderr_cannot_complete_or_advance_a_batch() {
        let txn = Transaction::without_poll();
        txn.inner.state.set(TxnState::Busy);
        let result = Rc::new(Cell::new(None));
        let callback = result.clone();
        txn.inner.batches.borrow_mut().push_back(Batch {
            commands: VecDeque::from(["REMOVE next".into()]),
            on_finished: Some(Box::new(move |ok| callback.set(Some(ok)))),
        });
        for line in ["OK", "READY", "ERROR diagnostic", "EVENT 1\tfinished\tok"] {
            txn.handle_line(&diagnostic_line(line));
        }
        assert_eq!(result.get(), None);
        assert_eq!(txn.inner.state.get(), TxnState::Busy);
        assert_eq!(txn.inner.batches.borrow()[0].commands.len(), 1);
        txn.fail_all_batches();
        assert_eq!(result.get(), Some(false));
    }

    #[test]
    fn oversized_records_never_become_protocol_lines() {
        let mut input = b"LOG ".to_vec();
        input.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 10));
        input.extend(b"\nOK\nERROR tail\n");
        let mut lines = Vec::new();
        for_each_line_lossy(&input[..], |line| {
            lines.push(line);
            true
        });
        assert_eq!(
            lines,
            ["LOG Oversized helper record omitted", "OK", "ERROR tail"]
        );
        // A continuation that happens to look like a response is dropped.
        let mut input = vec![b'x'; MAX_LINE_BYTES];
        input.extend(b"OK\n");
        let mut lines = Vec::new();
        for_each_line_lossy(&input[..], |line| {
            lines.push(line);
            true
        });
        assert_eq!(lines, ["LOG Oversized helper record omitted"]);
    }

    #[test]
    fn native_commands_require_a_matching_helper_and_reviewed_capability() {
        let other_backend = if EXPECTED_BACKEND == "apk" {
            "xbps"
        } else {
            "apk"
        };
        let matching = format!("READY backend={EXPECTED_BACKEND}");
        let reviewed = format!("{matching} reviewed=1");
        let wrong = format!("READY backend={other_backend} reviewed=1");
        let ambiguous = format!("{matching} backend={other_backend} reviewed=1");
        let maintenance = "REMOVE_FORCE a";
        let planned = "INSTALL a @EXPECT a-1_1:install";
        for (ready, command, sends) in [
            ("READY", maintenance, false),
            ("READY reviewed=1", planned, false),
            (&wrong, maintenance, false),
            ("READY backend=unknown reviewed=1", planned, false),
            (&ambiguous, planned, false),
            (&matching, maintenance, true),
            (&matching, planned, false),
            (&reviewed, planned, true),
            ("READY", "FLATPAK_REMOVE org.example.App", true),
        ] {
            let txn = Transaction::without_poll();
            txn.inner.state.set(TxnState::Spawning);
            let mut child = Command::new("cat")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            *txn.inner.stdin.borrow_mut() = child.stdin.take();
            let results = Rc::new(RefCell::new(Vec::new()));
            for queued in [command, "SYNC"] {
                let results = results.clone();
                txn.run_batch(vec![queued.to_string()], move |ok| {
                    results.borrow_mut().push(ok);
                });
            }

            txn.handle_line(ready);
            if sends && command.starts_with("FLATPAK_") {
                txn.handle_line("OK");
                assert_eq!(*results.borrow(), [true, false], "{ready}: {command}");
            } else if sends {
                // Add a barrier to prevent the end of the fixture initiating
                // a GLib idle timer shared with unrelated tests.
                txn.run_batch(vec!["VERIFY".into()], |_| {});
                txn.handle_line("OK");
                txn.handle_line("OK");
                assert_eq!(*results.borrow(), [true, true], "{ready}: {command}");
            } else {
                assert_eq!(*results.borrow(), [false, false], "{ready}: {command}");
            }
            txn.inner.stdin.borrow_mut().take();
            let output = child.wait_with_output().unwrap();
            let expected = if !sends {
                String::new()
            } else if command.starts_with("FLATPAK_") {
                format!("{command}\n")
            } else {
                format!("{command}\nSYNC\nVERIFY\n")
            };
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                expected,
                "{ready}"
            );
        }
    }

    /// Scratch directory under the system temp dir, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("caerus-{name}-{}", std::process::id()));
            if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir_all(&dir);
            }
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn fixture_helper_is_trusted(root: &Path, path: &Path, allow_user_owned: bool) -> bool {
        let root = root.canonicalize().unwrap();
        let effective = crate::backend::user::effective_id().unwrap();
        helper_is_trusted_under(path, &root, effective, allow_user_owned)
    }

    #[test]
    fn world_writable_helper_is_not_trusted() {
        let scratch = Scratch::new("helper-trust");
        let dir = &scratch.0;
        chmod(dir, 0o755);
        let helper = dir.join("caerus-helper");
        std::fs::write(&helper, "").unwrap();
        chmod(&helper, 0o755);
        assert!(fixture_helper_is_trusted(dir, &helper, true));
        chmod(&helper, 0o757);
        assert!(!fixture_helper_is_trusted(dir, &helper, true));
        assert!(!fixture_helper_is_trusted(dir, &dir.join("missing"), true));
    }

    #[test]
    fn user_owned_helper_needs_explicit_opt_in() {
        let scratch = Scratch::new("helper-owner");
        let helper = scratch.0.join("caerus-helper");
        chmod(&scratch.0, 0o755);
        std::fs::write(&helper, "").unwrap();
        chmod(&helper, 0o755);
        assert!(fixture_helper_is_trusted(&scratch.0, &helper, true));
        let owner = std::fs::metadata(&helper).unwrap().uid();
        assert_eq!(
            fixture_helper_is_trusted(&scratch.0, &helper, false),
            owner == 0
        );
    }

    #[test]
    fn user_owner_requires_opt_in_but_root_is_always_trusted() {
        assert!(owner_is_trusted(0, 1000, false));
        assert!(!owner_is_trusted(1000, 1000, false));
        assert!(owner_is_trusted(1000, 1000, true));
    }

    #[test]
    fn writable_ancestor_directory_is_not_trusted() {
        let scratch = Scratch::new("helper-ancestor");
        let inner = scratch.0.join("bin");
        std::fs::create_dir(&inner).unwrap();
        chmod(&inner, 0o755);
        let helper = inner.join("caerus-helper");
        std::fs::write(&helper, "").unwrap();
        chmod(&helper, 0o755);
        chmod(&scratch.0, 0o755);
        assert!(fixture_helper_is_trusted(&scratch.0, &helper, true));
        chmod(&scratch.0, 0o777);
        assert!(!fixture_helper_is_trusted(&scratch.0, &helper, true));
    }

    #[test]
    fn plain_commands_are_safe() {
        assert!(command_is_safe("SYNC"));
        assert!(command_is_safe("INSTALL foo bar-2.0"));
        assert!(command_is_safe("ADDREPO https://repo.example/current?a=b"));
        assert!(command_is_safe("INSTALL p\u{e4}ckage"));
        assert!(command_is_safe(""));
    }

    #[test]
    fn malformed_batch_fails_before_any_command_is_sent() {
        let transaction = Transaction::new();
        let result = Rc::new(Cell::new(None));
        let callback = result.clone();
        transaction.run_batch(
            vec!["SYNC".into(), "INSTALL foo\nREMOVE bar".into()],
            move |success| callback.set(Some(success)),
        );
        assert_eq!(result.get(), Some(false));
        assert!(transaction.inner.batches.borrow().is_empty());
        assert!(transaction.inner.stdin.borrow().is_none());
    }

    #[test]
    fn control_characters_are_rejected() {
        assert!(!command_is_safe("INSTALL foo\nREMOVE bar"));
        assert!(!command_is_safe("INSTALL foo\tbar"));
        assert!(!command_is_safe("INSTALL foo\u{0}"));
        assert!(!command_is_safe("INSTALL foo\u{1b}[31m"));
        assert!(!command_is_safe("\rINSTALL foo"));
    }

    #[test]
    fn malformed_batch_fails_without_queuing_valid_commands() {
        let txn = Transaction::without_poll();
        let result = Rc::new(Cell::new(None));
        let result_cb = result.clone();
        txn.run_batch(
            vec!["INSTALL good".into(), "REMOVE bad\nINSTALL other".into()],
            move |ok| result_cb.set(Some(ok)),
        );
        assert_eq!(result.get(), Some(false));
        assert!(txn.inner.batches.borrow().is_empty());
        assert_eq!(txn.inner.state.get(), TxnState::NotRunning);
    }

    #[test]
    fn empty_batch_succeeds_without_starting_helper() {
        let txn = Transaction::without_poll();
        let result = Rc::new(Cell::new(None));
        let result_cb = result.clone();
        txn.run_batch(Vec::new(), move |ok| result_cb.set(Some(ok)));
        assert_eq!(result.get(), Some(true));
        assert_eq!(txn.inner.state.get(), TxnState::NotRunning);
    }

    #[test]
    fn malformed_only_batch_fails() {
        let txn = Transaction::without_poll();
        let result = Rc::new(Cell::new(None));
        let result_cb = result.clone();
        txn.run_batch(vec!["INSTALL bad\nREMOVE other".into()], move |ok| {
            result_cb.set(Some(ok));
        });
        assert_eq!(result.get(), Some(false));
        assert!(txn.inner.batches.borrow().is_empty());
    }
}
