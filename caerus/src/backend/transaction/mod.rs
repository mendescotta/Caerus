// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs batches of commands through the helper, which does the work as root.

mod helper_path;
mod protocol;
#[cfg(test)]
mod tests;

use helper_path::{find_helper_path, find_pkexec_path};
use protocol::{
    batch_touches_package_database, command_is_safe, diagnostic_line, for_each_line_lossy,
    CommandRequirements, EXPECTED_BACKEND,
};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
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

    fn launch_paths(&self) -> Result<(PathBuf, PathBuf), &'static str> {
        #[cfg(test)]
        if let Some(paths) = self.inner.fixture_paths.borrow().as_ref() {
            return Ok(paths.clone());
        }
        let helper_path = find_helper_path().ok_or("ERROR caerus-helper not found")?;
        // Hand pkexec the resolved path that was checked.
        let helper_path = std::fs::canonicalize(&helper_path).unwrap_or(helper_path);
        let launcher = find_pkexec_path().ok_or("ERROR pkexec not found")?;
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
                // The outcome is a failure either way.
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
                // The outcome is a failure either way.
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                return false;
            }
        };
        if thread::Builder::new()
            .spawn(move || {
                // Only waits for all three to end; what they said was sent already.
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

/// Lines handled per GTK poll, so a flood cannot starve the main loop.
const MAX_LINES_PER_POLL: usize = 256;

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
