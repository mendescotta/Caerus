//! Runs `fwupdmgr` as the current user and streams its output. fwupdmgr does
//! the metadata/cabinet downloads and asks fwupd (which asks polkit) for
//! authorization itself; Caerus's privileged helper is not involved.
use crate::backend::firmware::{describe_exit, LineSplitter};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub enum CliEvent {
    /// One cleaned output line (stdout and stderr interleaved).
    Line(String),
    /// The run ended; every line has been delivered before this.
    Done(Result<(), String>),
}

/// Starts `program args` on background threads and returns the event
/// channel. `timeout` kills the process (use `None` for firmware writes,
/// which must never be interrupted). Stdin is closed, so a prompt fails
/// instead of hanging.
pub fn spawn(
    program: &Path,
    args: &[String],
    timeout: Option<Duration>,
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
    let (tx, rx) = mpsc::channel();
    let mut readers = Vec::new();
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
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("could not start a reader thread: {e}"));
            }
        }
    }
    let waiter = std::thread::Builder::new().spawn(move || {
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
                let _ = child.kill();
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
    });
    if waiter.is_err() {
        // The child is owned by the failed closure and dropped with it; it
        // keeps running detached, but nothing can be reported for it.
        return Err("could not start a worker thread".to_string());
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
}
