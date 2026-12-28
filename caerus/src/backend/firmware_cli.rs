// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs `fwupdmgr` as the current user and streams its output. fwupdmgr does
//! the metadata/cabinet downloads and asks fwupd (which asks polkit) for
//! authorization itself; Caerus's privileged helper is not involved.
use crate::backend::firmware::{describe_exit, LineSplitter};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub enum CliEvent {
    /// One cleaned output line (stdout and stderr interleaved).
    Line(String),
    /// The run ended; every line has been delivered before this.
    Done(Result<(), String>),
}

/// How long output may still arrive after the direct child has exited. A
/// descendant that keeps stdout/stderr open must not keep the page busy
/// forever. The limit starts at the child's exit, never earlier, so a
/// running firmware write is not affected.
const POST_EXIT_DRAIN: Duration = Duration::from_millis(1500);

/// Extra time, after the stray process group was told to terminate, for the
/// readers to flush what is left and reach EOF.
const POST_KILL_GRACE: Duration = Duration::from_millis(500);

type Stream = Box<dyn Read + Send>;

/// Set (under the lock) once `Done` has been sent. Readers send only while
/// holding the lock and seeing `false`, so nothing can follow `Done`.
type Closed = Arc<Mutex<bool>>;

/// Sends a line unless the run is already closed. Returns false once closed.
fn send_line(tx: &mpsc::Sender<CliEvent>, closed: &Closed, line: String) -> bool {
    let guard = closed
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *guard {
        return false;
    }
    // Fails only if nobody listens any more.
    let _ = tx.send(CliEvent::Line(line));
    true
}

/// Asks every process left in group `pgid` to terminate. That closes the
/// pipe ends a stray descendant holds, so the readers reach EOF. Only
/// called after the direct child exited and the drain deadline passed; the
/// firmware itself is written by the fwupd daemon, not by a descendant of
/// fwupdmgr, so this never interrupts a flash. SIGTERM, not SIGKILL.
fn terminate_group(pgid: u32) {
    let program = if Path::new("/bin/kill").exists() {
        "/bin/kill"
    } else {
        "kill"
    };
    // The group may have ended already.
    let _ = Command::new(program)
        .arg("-TERM")
        .arg("--")
        .arg(format!("-{pgid}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Starts `program args` on background threads and returns the event
/// channel. `timeout` kills the process (use `None` for firmware writes,
/// which must never be interrupted). Stdin is closed, so a prompt fails
/// instead of hanging. The reader and waiter threads are started before the
/// command is launched, so a worker that cannot be started returns an error
/// while no `fwupdmgr` (which could already submit an install) exists.
pub fn spawn(
    program: &Path,
    args: &[String],
    timeout: Option<Duration>,
) -> Result<mpsc::Receiver<CliEvent>, String> {
    spawn_with(program, args, timeout, |job| {
        std::thread::Builder::new().spawn(job).map(drop)
    })
}

/// Reads `stream` (delivered once the child exists) line by line, then
/// reports on `done`.
fn read_lines(
    streams: &mpsc::Receiver<Stream>,
    tx: &mpsc::Sender<CliEvent>,
    closed: &Closed,
    done: &mpsc::Sender<()>,
) {
    if let Ok(mut stream) = streams.recv() {
        let mut splitter = LineSplitter::default();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    for line in splitter.push(&buf[..n]) {
                        if !send_line(tx, closed, line) {
                            // Fails only if the other side has stopped waiting.
                            let _ = done.send(());
                            return;
                        }
                    }
                }
            }
        }
        if let Some(line) = splitter.finish() {
            send_line(tx, closed, line);
        }
    }
    // Fails only if the other side has stopped waiting.
    let _ = done.send(());
}

/// `spawn` with the thread starter for the supervising waiter injected
/// (tests make it fail).
fn spawn_with(
    program: &Path,
    args: &[String],
    timeout: Option<Duration>,
    start_waiter: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<mpsc::Receiver<CliEvent>, String> {
    let (tx, rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let closed: Closed = Arc::new(Mutex::new(false));
    // Reserve every worker first; each waits for what it supervises. If a
    // later step fails, dropping the senders ends the workers.
    let mut stream_senders = Vec::new();
    for _ in 0..2 {
        let (stream_tx, stream_rx) = mpsc::channel::<Stream>();
        let (tx, done) = (tx.clone(), done_tx.clone());
        let closed = Arc::clone(&closed);
        std::thread::Builder::new()
            .spawn(move || read_lines(&stream_rx, &tx, &closed, &done))
            .map_err(|e| format!("could not start a reader thread: {e}"))?;
        stream_senders.push(stream_tx);
    }
    drop(done_tx);
    let (child_tx, child_rx) = mpsc::channel::<Child>();
    let waiter_tx = tx;
    let waiter_closed = Arc::clone(&closed);
    let job = move || {
        let Ok(mut child) = child_rx.recv() else {
            return;
        };
        let pgid = child.id();
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => break Err(e),
            }
            if !timed_out && timeout.is_some_and(|limit| started.elapsed() >= limit) {
                timed_out = true;
                // It may have ended already.
                let _ = child.kill();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        // Wait for the readers to reach EOF, but only for a bounded time
        // after the child exited: a descendant may hold the pipes open.
        let deadline = Instant::now() + POST_EXIT_DRAIN;
        let mut finished = 0;
        while finished < 2 {
            let left = deadline.saturating_duration_since(Instant::now());
            if done_rx.recv_timeout(left).is_err() {
                break;
            }
            finished += 1;
        }
        if finished < 2 {
            // A stray descendant still holds a pipe. End its process group
            // so the readers get EOF instead of living on indefinitely.
            terminate_group(pgid);
            let deadline = Instant::now() + POST_KILL_GRACE;
            while finished < 2 {
                let left = deadline.saturating_duration_since(Instant::now());
                if done_rx.recv_timeout(left).is_err() {
                    break;
                }
                finished += 1;
            }
        }
        let outcome = match status {
            Ok(status) => describe_exit(status.code(), timed_out),
            Err(e) => Err(format!("could not wait for fwupdmgr: {e}")),
        };
        // Close and send under the lock: no reader can deliver a line after
        // this, even one still blocked on a pipe a descendant keeps open.
        let mut closed = waiter_closed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *closed = true;
        // Fails only if nobody listens any more.
        let _ = waiter_tx.send(CliEvent::Done(outcome));
    };
    start_waiter(Box::new(job)).map_err(|e| format!("could not start a worker thread: {e}"))?;
    let mut child = Command::new(program)
        .args(args)
        // fwupdmgr treats an argument naming an existing file as a local
        // install; a fixed directory keeps a stray file from matching.
        .current_dir("/")
        // Own process group (pgid == pid), so stray descendants can be ended
        // as a group once the run is over.
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.display()))?;
    let streams = [
        child.stdout.take().map(|s| Box::new(s) as Stream),
        child.stderr.take().map(|s| Box::new(s) as Stream),
    ];
    for (sender, stream) in stream_senders.into_iter().zip(streams) {
        if let Some(stream) = stream {
            // Fails only if the other side has stopped waiting.
            let _ = sender.send(stream);
        }
    }
    // The waiter owns the child from here on; if it is gone, nothing is
    // left supervising it, so it must not keep running.
    if let Err(mpsc::SendError(mut orphan)) = child_tx.send(child) {
        // It may have ended already.
        let _ = orphan.kill();
        let _ = orphan.wait();
        return Err("could not supervise fwupdmgr".to_string());
    }
    Ok(rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::firmware::test_support::PrivateDir;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    /// An executable shell script in its own private directory (the
    /// directory lives as long as the returned guard).
    fn script(name: &str, body: &str) -> (PrivateDir, std::path::PathBuf) {
        let dir = PrivateDir::new(&format!("fwcli-{name}"));
        let path = dir.path().join("tool");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
            .unwrap()
            .write_all(format!("#!/bin/sh\n{body}\n").as_bytes())
            .unwrap();
        (dir, path)
    }

    /// `spawn`, retried while another test's fork still holds the freshly
    /// written script open (ETXTBSY).
    fn start(tool: &Path, args: &[String], timeout: Option<Duration>) -> mpsc::Receiver<CliEvent> {
        for _ in 0..50 {
            match spawn(tool, args, timeout) {
                Ok(rx) => return rx,
                Err(e) if e.contains("busy") => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => panic!("{e}"),
            }
        }
        panic!("script stayed busy");
    }

    fn collect(rx: &mpsc::Receiver<CliEvent>) -> (Vec<String>, Result<(), String>) {
        let mut lines = Vec::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                CliEvent::Line(l) => lines.push(l),
                CliEvent::Done(r) => return (lines, r),
            }
        }
    }

    #[test]
    fn streams_both_streams_then_reports_success() {
        let (_dir, tool) = script("ok", "echo out; echo err >&2; echo \"$1\"");
        let rx = start(&tool, &["arg".to_string()], None);
        let (mut lines, result) = collect(&rx);
        lines.sort();
        assert_eq!(lines, ["arg", "err", "out"]);
        assert!(result.is_ok());
    }

    #[test]
    fn failure_and_timeout_are_reported() {
        let (_dir, tool) = script("fail", "echo bad; exit 3");
        let (lines, result) = collect(&start(&tool, &[], None));
        assert_eq!(lines, ["bad"]);
        assert!(result.unwrap_err().contains("status 3"));

        let (_dir, tool) = script("slow", "exec sleep 30");
        let (_, result) = collect(&start(&tool, &[], Some(Duration::from_millis(200))));
        assert!(result.unwrap_err().contains("stopped"));
    }

    #[test]
    fn stdin_is_closed_and_missing_program_errors() {
        let (_dir, tool) = script("stdin", "read x || echo eof");
        let (lines, _) = collect(&start(&tool, &[], None));
        assert_eq!(lines, ["eof"]);
        assert!(spawn(Path::new("/nonexistent/fwupdmgr"), &[], None).is_err());
    }

    #[test]
    fn a_failed_worker_start_never_launches_the_command() {
        let dir = PrivateDir::new("fwcli-marker");
        let marker = dir.path().join("ran");
        let (_dir, tool) = script("waiter", &format!("echo run > '{}'", marker.display()));
        let result = spawn_with(&tool, &[], None, |_job| {
            Err(std::io::Error::other("no threads"))
        });
        assert!(result.unwrap_err().contains("worker thread"));
        // Had the script been started it would have written the marker
        // within moments; give it a bounded chance to.
        std::thread::sleep(Duration::from_millis(300));
        assert!(!marker.exists(), "the command ran without supervision");
    }

    #[test]
    fn a_descendant_holding_the_pipes_does_not_delay_the_end() {
        // The direct child exits at once; a background process keeps stdout
        // open for a while.
        let (_dir, tool) = script("pipes", "echo early\nsleep 6 &\nexit 0");
        let started = Instant::now();
        let (lines, result) = collect(&start(&tool, &[], None));
        assert!(started.elapsed() < Duration::from_secs(5), "waited for EOF");
        assert!(lines.contains(&"early".to_string()));
        assert!(result.is_ok());
    }

    #[test]
    fn a_stray_descendant_is_ended_and_nothing_follows_done() {
        // The child exits at once; a background `sleep` holds the pipes far
        // longer than the test waits, so only terminating the group lets
        // the readers end (channel disconnects) and the process vanish.
        let dir = PrivateDir::new("fwcli-stray-pid");
        let pidfile = dir.path().join("pid");
        let (_dir, tool) = script(
            "stray",
            &format!(
                "echo early\nsleep 30 &\necho $! > '{}'\nexit 0",
                pidfile.display()
            ),
        );
        let rx = start(&tool, &[], None);
        let (lines, result) = collect(&rx);
        assert!(lines.contains(&"early".to_string()));
        assert!(result.is_ok());
        match rx.recv_timeout(Duration::from_secs(5)) {
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
            other => panic!(
                "readers still alive or delivered after Done: {:?}",
                other.is_ok()
            ),
        }
        let pid = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .to_string();
        // The stray is reparented once the script exits; where PID 1 does not
        // reap (CI containers) a terminated stray lingers as a zombie, which
        // `kill -0` still reports. Running means present and not a zombie.
        let alive = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
                stat.rsplit_once(") ")
                    .and_then(|(_, rest)| rest.chars().next())
                    .is_some_and(|state| state != 'Z' && state != 'X')
            })
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!alive(), "stray descendant {pid} survived the group kill");
    }

    #[test]
    fn readers_deliver_nothing_once_closed() {
        let (tx, rx) = mpsc::channel();
        let closed: Closed = Arc::new(Mutex::new(false));
        assert!(send_line(&tx, &closed, "a".into()));
        *closed.lock().unwrap() = true;
        assert!(!send_line(&tx, &closed, "b".into()));
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn a_running_install_is_not_cut_off_by_the_drain_limit() {
        // Output well after the drain limit, while the child still runs.
        let (_dir, tool) = script("long", "sleep 2\necho late");
        let (lines, result) = collect(&start(&tool, &[], None));
        assert_eq!(lines, ["late"]);
        assert!(result.is_ok());
    }
}
