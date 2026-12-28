// SPDX-License-Identifier: GPL-3.0-or-later
//! Unpacking files from an AppImage: with `unsquashfs`, or by running the
//! AppImage itself when the user agreed to that.
use super::scratch::{runner_bases, ScratchGuard, RUNNER_PREFIX};
use crate::backend::appimage_elf::squashfs_offset;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// A way to unpack the paths matching a pattern into `squashfs-root`.
pub(super) enum Extractor<'a> {
    Static(&'a Path, u64),
    Runtime(&'a Path),
}

impl Extractor<'_> {
    pub(super) fn extract(&self, dir: &Path, pattern: &str) -> Result<(), String> {
        match self {
            Self::Static(path, offset) => extract_matching_static(path, dir, pattern, *offset),
            Self::Runtime(path) => extract_matching_running(path, dir, pattern),
        }
    }
}

/// Where `source`'s squashfs image starts, if it can be read without running
/// the AppImage: `unsquashfs` is installed and the image's `hsqs` magic sits
/// where the ELF header says.
pub(super) fn static_offset(source: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    which_tool("unsquashfs")?;
    let offset = squashfs_offset(source)?;
    let mut magic = [0u8; 4];
    let mut file = std::fs::File::open(source).ok()?;
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut magic).ok()?;
    (&magic == b"hsqs").then_some(offset)
}

pub(super) fn which_tool(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// Whether adding `source` has to run its code. False when the metadata can
/// be read from the image with `unsquashfs`, so the user is not asked to
/// trust a program that is never started.
pub fn extraction_runs_the_appimage(source: &Path) -> bool {
    static_offset(source).is_none()
}

/// Reads matching paths out of the squashfs image with `unsquashfs`, which
/// parses data and never executes it.
fn extract_matching_static(
    source: &Path,
    dir: &Path,
    pattern: &str,
    offset: u64,
) -> Result<(), String> {
    let mut command = Command::new("unsquashfs");
    command
        .args(["-no-progress", "-force", "-offset"])
        .arg(offset.to_string())
        .arg("-dest")
        .arg(dir.join("squashfs-root"))
        .arg(source)
        .arg(pattern)
        .current_dir(dir);
    supervise(command, source, EXTRACT_TIMEOUT)
}

/// Runs the AppImage's own `--appimage-extract <pattern>` in `dir`,
/// unpacking only the matching paths into `dir/squashfs-root`. Only used
/// when the image cannot be read statically.
fn extract_matching_running(source: &Path, dir: &Path, pattern: &str) -> Result<(), String> {
    let mut command = Command::new(source);
    command
        .arg("--appimage-extract")
        .arg(pattern)
        .current_dir(dir);
    supervise(command, source, EXTRACT_TIMEOUT)
}

/// Runs an extraction of `source` and waits for it. On failure the error
/// carries the exit status and the last line of its error output (a full
/// disk, say), not a guess.
///
/// Bounded by `timeout`: the AppImage decides how much work there is, so an
/// extraction that never ends is killed rather than leaving the
/// integration, and the Add button, waiting forever.
pub(super) fn supervise(
    mut command: Command,
    source: &Path,
    timeout: std::time::Duration,
) -> Result<(), String> {
    use std::io::Read;
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            format!(
                "could not run {}: {e}",
                command.get_program().to_string_lossy()
            )
        })?;
    // Drained on its own thread so a chatty runtime can't block on a full
    // pipe; only the tail is kept, for the error message.
    let (stderr_tx, stderr_rx) = std::sync::mpsc::channel();
    if let Some(mut pipe) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut tail = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                tail.extend_from_slice(&chunk[..n]);
                if tail.len() > 16 * 1024 {
                    tail.drain(..tail.len() - 16 * 1024);
                }
            }
            // Fails only if nobody listens any more.
            let _ = stderr_tx.send(tail);
        });
    }
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                // It may have ended already.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{} did not finish extracting within {} seconds",
                    source.display(),
                    timeout.as_secs()
                ));
            }
            Err(e) => {
                // Never leave the runtime extracting unsupervised.
                let _ = child.kill();
                // It may have ended already.
                let _ = child.wait();
                return Err(format!("could not wait for {}: {e}", source.display()));
            }
        }
    };
    if status.success() {
        return Ok(());
    }
    // A runtime that left a child holding stderr open mustn't hang us here.
    let stderr = stderr_rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .unwrap_or_default();
    let stderr = String::from_utf8_lossy(&stderr);
    let reason = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it may not be an AppImage");
    Err(format!(
        "could not extract {} ({status}): {reason}",
        source.display()
    ))
}

const EXTRACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Whether programs can be executed from `dir`'s filesystem, from the mount
/// options in `/proc/self/mountinfo` (the longest matching mount point wins).
/// Unreadable mount data counts as allowed; a real failure then surfaces
/// when the copy is started.
pub(super) fn dir_allows_exec(dir: &Path) -> bool {
    let Ok(dir) = dir.canonicalize() else {
        return true;
    };
    let Ok(mounts) = std::fs::read_to_string("/proc/self/mountinfo") else {
        return true;
    };
    let unescape = |field: &str| field.replace("\\040", " ");
    mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let mount_point = PathBuf::from(unescape(fields.nth(4)?));
            let options = fields.next()?;
            dir.starts_with(&mount_point)
                .then(|| (mount_point.components().count(), options))
        })
        .max_by_key(|(depth, _)| *depth)
        .is_none_or(|(_, options)| !options.split(',').any(|o| o == "noexec"))
}

/// A private directory that can run programs: `preferred` when its mount
/// allows it, otherwise a new 0700 directory under the runtime or temp dir.
pub(super) fn exec_capable_runner_dir(
    preferred: &Path,
) -> Result<(PathBuf, Option<ScratchGuard>), String> {
    use std::os::unix::fs::DirBuilderExt;
    if dir_allows_exec(preferred) {
        return Ok((preferred.to_path_buf(), None));
    }
    for base in runner_bases().filter(|b| dir_allows_exec(b)) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = base.join(format!(
            "{RUNNER_PREFIX}{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        if std::fs::DirBuilder::new().mode(0o700).create(&dir).is_ok() {
            return Ok((dir.clone(), Some(ScratchGuard(dir))));
        }
    }
    Err(
        "no private directory that allows running programs was found \
         (the cache directory is mounted noexec)"
            .to_string(),
    )
}
