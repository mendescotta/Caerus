//! Runs `fwupdmgr` as the current user and streams its output. fwupdmgr does
//! the metadata/cabinet downloads and asks fwupd (which asks polkit) for
//! authorization itself; Caerus's privileged helper is not involved.
use crate::backend::firmware::{describe_exit, LineSplitter};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub enum CliEvent {
    /// One cleaned output line (stdout and stderr interleaved).
    Line(String),
    /// The run ended; every line has been delivered before this.
    Done(Result<(), String>),
}

type SharedChild = Arc<Mutex<Child>>;

fn lock(child: &SharedChild) -> MutexGuard<'_, Child> {
    child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Kills the child and waits for it, so none is left running or a zombie.
fn kill_and_reap(child: &SharedChild) {
    let mut child = lock(child);
    let _ = child.kill();
    let _ = child.wait();
}

/// Starts `program args` on background threads and returns the event
/// channel. `timeout` kills the process (use `None` for firmware writes,
/// which must never be interrupted). Stdin is closed, so a prompt fails
/// instead of hanging. If a worker thread cannot be started, the child is
/// killed and reaped before the error is returned, so a failed start never
/// leaves an unsupervised `fwupdmgr` running.
pub fn spawn(
    program: &Path,
    args: &[String],
    timeout: Option<Duration>,
) -> Result<mpsc::Receiver<CliEvent>, String> {
    spawn_with(program, args, timeout, |job| {
        std::thread::Builder::new().spawn(job).map(drop)
    })
}

/// `spawn` with the thread starter for the supervising waiter injected
/// (tests make it fail).
fn spawn_with(
    program: &Path,
    args: &[String],
    timeout: Option<Duration>,
    start_waiter: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
) -> Result<mpsc::Receiver<CliEvent>, String> {
    let mut child = Command::new(program)
        .args(args)
        // fwupdmgr treats an argument naming an existing file as a local
        // install; a fixed directory keeps a stray file from matching.
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.display()))?;
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>),
    ];
    // From here on a failure must reap the child: it is shared with the
    // waiter, which owns it only once it runs.
    let child: SharedChild = Arc::new(Mutex::new(child));
    let (tx, rx) = mpsc::channel();
    let mut readers = Vec::new();
    for mut stream in streams.into_iter().flatten() {
        let tx = tx.clone();
        let reader = std::thread::Builder::new().spawn(move || {
            let mut splitter = LineSplitter::default();
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        for line in splitter.push(&buf[..n]) {
                            let _ = tx.send(CliEvent::Line(line));
                        }
                    }
                }
            }
            if let Some(line) = splitter.finish() {
                let _ = tx.send(CliEvent::Line(line));
            }
        });
        match reader {
            Ok(handle) => readers.push(handle),
            Err(e) => {
                kill_and_reap(&child);
                return Err(format!("could not start a reader thread: {e}"));
            }
        }
    }
    let waiter_child = Arc::clone(&child);
    let job = move || {
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            match lock(&waiter_child).try_wait() {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => {}
                Err(e) => break Err(e),
            }
            if !timed_out && timeout.is_some_and(|limit| started.elapsed() >= limit) {
                timed_out = true;
                let _ = lock(&waiter_child).kill();
            }
            std::thread::sleep(Duration::from_millis(100));
        };
        for reader in readers {
            let _ = reader.join();
        }
        let outcome = match status {
            Ok(status) => describe_exit(status.code(), timed_out),
            Err(e) => Err(format!("could not wait for fwupdmgr: {e}")),
        };
        let _ = tx.send(CliEvent::Done(outcome));
    };
    if let Err(e) = start_waiter(Box::new(job)) {
        kill_and_reap(&child);
        return Err(format!("could not start a worker thread: {e}"));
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
    fn a_failed_waiter_start_reaps_the_child() {
        let dir = PrivateDir::new("fwcli-pid");
        let pidfile = dir.path().join("pid");
        // The pid is written before anything else happens.
        let (_dir, tool) = script(
            "waiter",
            &format!("echo $$ > '{}'\nexec sleep 30", pidfile.display()),
        );
        // The failing starter first waits (bounded) until the child has
        // written its pid, so the check below cannot pass vacuously.
        let seen = std::cell::RefCell::new(None);
        let result = (0..50)
            .find_map(|_| {
                let attempt = spawn_with(&tool, &[], None, |_job| {
                    let started = Instant::now();
                    loop {
                        let text = std::fs::read_to_string(&pidfile).unwrap_or_default();
                        if text.ends_with('\n') {
                            *seen.borrow_mut() = Some(text.trim().to_string());
                            break;
                        }
                        assert!(
                            started.elapsed() < Duration::from_secs(2),
                            "the script never wrote its pid"
                        );
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(std::io::Error::other("no threads"))
                });
                match attempt {
                    Err(e) if e.contains("busy") => {
                        std::thread::sleep(Duration::from_millis(50));
                        None
                    }
                    other => Some(other),
                }
            })
            .expect("script stayed busy");
        assert!(result.unwrap_err().contains("worker thread"));
        let pid = seen.into_inner().expect("pid was never read");
        // Killed and waited for: no /proc entry (a zombie would keep one).
        assert!(!Path::new("/proc").join(&pid).exists(), "child {pid} left");
    }
}
