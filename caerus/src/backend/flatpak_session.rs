// SPDX-License-Identifier: GPL-3.0-or-later
//! Unprivileged `Session` backed directly by the `flatpak` CLI: one child
//! process per command, no persistent helper and no idle timer (unlike
//! `Transaction`, which keeps one alive to amortize pkexec auth cost — a
//! cost that doesn't exist for unprivileged flatpak calls).
use crate::backend::flatpak_progress;
pub use crate::backend::session::FlatpakScope;
use crate::backend::session::Session;
use crate::backend::transaction::DisconnectReason;
use caerus_core::event::Event;
use caerus_core::flatpak::{Command as FlatpakCommand, Output};
use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Read};
use std::process::Stdio;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

/// The `flatpak` arguments for one command line, built and validated by
/// the same shared protocol module caerus-helper uses for system scope.
/// `-v` is kept on transaction verbs for the progress parser.
fn argv_for(verb: &str, rest: &str, scope: FlatpakScope) -> Option<Vec<String>> {
    let command = FlatpakCommand::parse(verb, rest)?.ok()?;
    Some(
        command
            .arguments(scope, Output::Progress)
            .into_iter()
            .map(String::from)
            .collect(),
    )
}

enum WorkerMsg {
    Line(String),
    /// One command's child exited successfully: its rows are done.
    CommandSucceeded,
    Done(bool),
}

type LogCb = Rc<dyn Fn(&str)>;
type LogCbs = RefCell<Vec<(u64, LogCb)>>;
type DisconnectedCb = Rc<dyn Fn(DisconnectReason)>;
type DisconnectedCbs = RefCell<Vec<(u64, DisconnectedCb)>>;

pub struct FlatpakSession {
    scope: FlatpakScope,
    next_listener_id: Cell<u64>,
    on_log: LogCbs,
    on_disconnected: DisconnectedCbs,
}

impl FlatpakSession {
    pub fn new(scope: FlatpakScope) -> Self {
        Self {
            scope,
            next_listener_id: Cell::new(0),
            on_log: RefCell::new(Vec::new()),
            on_disconnected: RefCell::new(Vec::new()),
        }
    }

    fn next_id(&self) -> u64 {
        let id = self.next_listener_id.get();
        self.next_listener_id.set(id + 1);
        id
    }
}

/// Calls `f` with each non-empty record of `reader`'s output as it arrives.
/// Records end at `\n` or `\r`: Flatpak redraws its progress line with a
/// bare `\r`, and waiting for a newline would hold every update back until
/// the operation ends. Invalid UTF-8 is replaced, never fatal.
fn for_each_record(reader: impl Read, mut f: impl FnMut(String)) {
    let mut reader = BufReader::new(reader);
    let mut record = Vec::new();
    loop {
        let consumed = match reader.fill_buf() {
            Ok([]) => break,
            Ok(buf) => {
                for &byte in buf {
                    if byte == b'\n' || byte == b'\r' {
                        if !record.is_empty() {
                            f(String::from_utf8_lossy(&record).into_owned());
                            record.clear();
                        }
                    } else {
                        record.push(byte);
                    }
                }
                buf.len()
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => 0,
            Err(_) => break,
        };
        reader.consume(consumed);
    }
    if !record.is_empty() {
        f(String::from_utf8_lossy(&record).into_owned());
    }
}

fn run_command(commands: &[String], scope: FlatpakScope, tx: &mpsc::Sender<WorkerMsg>) -> bool {
    for command in commands {
        let Some((verb, arg)) = command.split_once(' ') else {
            return false;
        };
        let Some(argv) = argv_for(verb, arg, scope) else {
            return false;
        };
        // `flatpak::command` pins the locale: `parse_line` only recognizes
        // the English "Installing"/"Updating"/"Uninstalling" text.
        let child = crate::backend::flatpak::command()
            .args(&argv)
            // Progress output: `flatpak_progress::Tracker` reads its redraws.
            // Without stdin a question `-y` does not answer fails at once.
            .env("FLATPAK_FANCY_OUTPUT", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(error) => {
                // Fails only if nobody listens any more.
                let _ = tx.send(WorkerMsg::Line(format!("Could not run flatpak: {error}")));
                return false;
            }
        };
        // `Builder::spawn`, not `thread::spawn`: if the OS refuses a new
        // thread here, this runs on a GTK action callback, where unwinding
        // across the C call boundary is undefined behaviour. On failure,
        // `stderr` (moved into the closure that never ran) drops with it,
        // closing our end of the pipe so the child's stderr writes fail
        // instead of filling the pipe buffer and blocking it.
        let stderr_thread = child.stderr.take().and_then(|stderr| {
            let tx = tx.clone();
            std::thread::Builder::new()
                .spawn(move || {
                    for_each_record(stderr, |line| {
                        // Fails only if nobody listens any more.
                        let _ = tx.send(WorkerMsg::Line(line));
                    });
                })
                .ok()
        });
        if let Some(stdout) = child.stdout.take() {
            for_each_record(stdout, |line| {
                // Fails only if nobody listens any more.
                let _ = tx.send(WorkerMsg::Line(line));
            });
        }
        if let Some(stderr_thread) = stderr_thread {
            // Its lines were already sent; a panic there changes nothing here.
            let _ = stderr_thread.join();
        }
        let Ok(status) = child.wait() else {
            return false;
        };
        if !status.success() {
            return false;
        }
        // Success comes from the exit status, never from Flatpak's
        // "… complete." text, which it prints after a failure too.
        let _ = tx.send(WorkerMsg::CommandSucceeded);
    }
    true
}

impl Session for FlatpakSession {
    /// A user installation never asks; the system helper may.
    fn may_need_authorization(&self) -> bool {
        self.scope == FlatpakScope::System
    }

    fn connect_log(&self, f: Box<dyn Fn(&str)>) -> u64 {
        let id = self.next_id();
        self.on_log.borrow_mut().push((id, Rc::from(f)));
        id
    }

    fn disconnect_log(&self, id: u64) {
        self.on_log.borrow_mut().retain(|(i, _)| *i != id);
    }

    fn connect_disconnected(&self, f: Box<dyn Fn(DisconnectReason)>) -> u64 {
        let id = self.next_id();
        self.on_disconnected.borrow_mut().push((id, Rc::from(f)));
        id
    }

    fn disconnect_disconnected(&self, id: u64) {
        self.on_disconnected.borrow_mut().retain(|(i, _)| *i != id);
    }

    fn run_batch(&self, commands: Vec<String>, on_finished: Box<dyn FnOnce(bool)>) {
        let scope = self.scope;
        let log_cbs: Vec<LogCb> = self
            .on_log
            .borrow()
            .iter()
            .map(|(_, f)| f.clone())
            .collect();
        let (tx, rx) = mpsc::channel();
        // `Builder::spawn`: see the stderr-thread comment in `run_command`
        // for why this must not panic on an action callback.
        if std::thread::Builder::new()
            .spawn(move || {
                let ok = run_command(&commands, scope, &tx);
                // Fails only if nobody listens any more.
                let _ = tx.send(WorkerMsg::Done(ok));
            })
            .is_err()
        {
            on_finished(false);
            return;
        }
        let on_finished = RefCell::new(Some(on_finished));
        let mut tracker = flatpak_progress::Tracker::default();
        glib::source::timeout_add_local(Duration::from_millis(15), move || loop {
            match rx.try_recv() {
                Ok(WorkerMsg::Line(line)) => {
                    let observation = tracker.observe(&line);
                    for event in &observation.events {
                        let encoded = event.encode();
                        for cb in &log_cbs {
                            cb(&encoded);
                        }
                    }
                    if observation.redraw {
                        continue;
                    }
                    let log_line = format!("LOG {line}");
                    for cb in &log_cbs {
                        cb(&log_line);
                    }
                }
                Ok(WorkerMsg::CommandSucceeded) => {
                    let encoded = Event::Finished(true).encode();
                    for cb in &log_cbs {
                        cb(&encoded);
                    }
                }
                Ok(WorkerMsg::Done(ok)) => {
                    if let Some(cb) = on_finished.borrow_mut().take() {
                        cb(ok);
                    }
                    return glib::ControlFlow::Break;
                }
                Err(mpsc::TryRecvError::Empty) => return glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if let Some(cb) = on_finished.borrow_mut().take() {
                        cb(false);
                    }
                    return glib::ControlFlow::Break;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_end_at_carriage_returns_and_newlines() {
        let mut records = Vec::new();
        for_each_record(
            &b"Installing\xe2\x80\xa6\rInstalling\xe2\x80\xa6  8%\r\r100%\nInstallation complete.\npartial"[..],
            |record| records.push(record),
        );
        assert_eq!(
            records,
            [
                "Installing…",
                "Installing…  8%",
                "100%",
                "Installation complete.",
                "partial"
            ]
        );
    }

    #[test]
    fn only_the_system_installation_may_need_authorization() {
        assert!(!FlatpakSession::new(FlatpakScope::User).may_need_authorization());
        assert!(FlatpakSession::new(FlatpakScope::System).may_need_authorization());
    }
    use caerus_core::event::Event;
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn argv_for_remote_add_and_remove() {
        assert_eq!(
            argv_for(
                "FLATPAK_REMOTE_ADD",
                "flathub https://flathub.org/repo/flathub.flatpakrepo",
                FlatpakScope::User
            ),
            Some(vec![
                "remote-add".to_string(),
                "--user".to_string(),
                "--if-not-exists".to_string(),
                "--".to_string(),
                "flathub".to_string(),
                "https://flathub.org/repo/flathub.flatpakrepo".to_string(),
            ])
        );
        assert_eq!(
            argv_for("FLATPAK_REMOTE_REMOVE", "flathub", FlatpakScope::System),
            Some(vec![
                "remote-delete".to_string(),
                "--system".to_string(),
                "--".to_string(),
                "flathub".to_string(),
            ])
        );
        assert_eq!(
            argv_for("FLATPAK_REMOTE_ADD", "onlyname", FlatpakScope::User),
            None
        );
    }

    #[test]
    fn user_scope_rejects_option_like_and_malformed_arguments() {
        for (verb, rest) in [
            ("FLATPAK_REMOTE_ADD", "--from https://flathub.org/x"),
            ("FLATPAK_REMOTE_ADD", "my remote https://flathub.org/x"),
            ("FLATPAK_REMOTE_REMOVE", "-rf"),
            ("FLATPAK_INSTALL", "flathub --reinstall"),
            ("FLATPAK_REMOVE", "--all"),
        ] {
            assert_eq!(
                argv_for(verb, rest, FlatpakScope::User),
                None,
                "{verb} {rest}"
            );
        }
    }

    #[test]
    fn install_names_the_rows_remote_and_branch() {
        assert_eq!(
            argv_for(
                "FLATPAK_INSTALL",
                "flathub-beta org.example.App//beta",
                FlatpakScope::User
            ),
            Some(
                [
                    "install",
                    "--user",
                    "-y",
                    "-v",
                    "--",
                    "flathub-beta",
                    "org.example.App//beta"
                ]
                .map(String::from)
                .to_vec()
            )
        );
    }

    #[test]
    #[ignore = "mutates the process-wide PATH; run with --ignored --test-threads=1"]
    fn remote_removal_failure_is_surfaced_not_swallowed() {
        let root = std::env::temp_dir().join(format!(
            "caerus-flatpak-session-remoterm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let flatpak = root.join("flatpak");
        std::fs::write(
            &flatpak,
            "#!/bin/sh\necho 'error: remote still has installed apps' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&flatpak, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &root);

        let session = FlatpakSession::new(FlatpakScope::User);
        let log_lines: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let log_lines = log_lines.clone();
            session.connect_log(Box::new(move |line| {
                log_lines.borrow_mut().push(line.to_string());
            }));
        }
        let finished = Rc::new(Cell::new(None));
        {
            let finished = finished.clone();
            session.run_batch(
                vec!["FLATPAK_REMOTE_REMOVE flathub".into()],
                Box::new(move |ok| finished.set(Some(ok))),
            );
        }
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while finished.get().is_none() && std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(old_path) = old_path {
            std::env::set_var("PATH", old_path);
        }
        assert_eq!(
            finished.get(),
            Some(false),
            "a failed remote-delete must not report success"
        );
        assert!(
            log_lines
                .borrow()
                .iter()
                .any(|l| l.contains("remote still has installed apps")),
            "flatpak's stderr explanation must reach the log, not just the success/failure flag: {:?}",
            log_lines.borrow()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "mutates the process-wide PATH; run with --ignored --test-threads=1"]
    fn run_batch_spawns_flatpak_and_reports_success() {
        let root = std::env::temp_dir().join(format!(
            "caerus-flatpak-session-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&root).unwrap();
        let flatpak = root.join("flatpak");
        std::fs::write(
            &flatpak,
            "#!/bin/sh\necho 'Installing org.example.App/x86_64/stable from flathub'\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&flatpak, std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &root);

        let session = FlatpakSession::new(FlatpakScope::User);
        let events: Rc<RefCell<Vec<Event>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let events = events.clone();
            session.connect_log(Box::new(move |line| {
                if let Some(event) = Event::parse(line) {
                    events.borrow_mut().push(event);
                }
            }));
        }
        let finished = Rc::new(Cell::new(None));
        {
            let finished = finished.clone();
            session.run_batch(
                vec!["FLATPAK_INSTALL flathub org.example.App//stable".into()],
                Box::new(move |ok| finished.set(Some(ok))),
            );
        }
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while finished.get().is_none() && std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(old_path) = old_path {
            std::env::set_var("PATH", old_path);
        }
        assert_eq!(finished.get(), Some(true));
        assert!(matches!(
            events.borrow().first(),
            Some(Event::Package { .. })
        ));
        assert_eq!(events.borrow().last(), Some(&Event::Finished(true)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
