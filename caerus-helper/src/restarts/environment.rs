// SPDX-License-Identifier: GPL-3.0-or-later
use caerus_core::process::{self, Mapping, Stat};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::{env, process as own_process};

/// Where to look, and as whom.
#[derive(Debug, Clone)]
pub struct Environment {
    pub processes: PathBuf,
    /// Where the paths of libraries start.
    pub root: PathBuf,
    /// Folders with runit services, the supervised one first.
    pub services: Vec<PathBuf>,
    pub modules: Vec<PathBuf>,
    /// The release of the running kernel.
    pub kernel: Option<String>,
    pub own_pid: u32,
    /// Who uses the GUI, if known.
    pub user: Option<u32>,
    /// The largest file that is read.
    pub max_bytes: usize,
}

/// A process, its session and its user.
#[derive(Debug, Clone)]
pub(super) struct Process {
    pub(super) stat: Stat,
    pub(super) user: u32,
}

/// Where a path leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    File {
        device: u64,
        inode: u64,
    },
    Missing,
    /// It could not be looked up, which proves nothing.
    Unknown,
}

pub(super) struct Mappings {
    pub(super) files: Vec<Mapping>,
    pub(super) is_complete: bool,
}

impl Environment {
    pub fn system() -> Self {
        let kernel = fs::read_to_string("/proc/sys/kernel/osrelease");
        // Without it, a missing kernel is not noticed.
        let kernel = kernel.ok().map(|release| release.trim().to_string());
        Self {
            processes: "/proc".into(),
            root: "/".into(),
            services: vec![
                "/run/runit/runsvdir/current".into(),
                "/var/service".into(),
                "/etc/runit/runsvdir/current".into(),
            ],
            modules: vec!["/usr/lib/modules".into(), "/lib/modules".into()],
            kernel: kernel.filter(|name| !name.is_empty() && !name.contains('/')),
            own_pid: own_process::id(),
            user: env::var("PKEXEC_UID")
                .ok()
                .and_then(|user| user.parse().ok()),
            max_bytes: 4 * 1024 * 1024,
        }
    }

    /// Whether the modules of the running kernel are there, if that is known.
    pub(super) fn has_kernel(&self) -> Option<bool> {
        let Some(kernel) = &self.kernel else {
            return Some(false);
        };
        let mut is_known = true;
        for folder in &self.modules {
            match fs::metadata(folder.join(kernel)) {
                Ok(metadata) if metadata.is_dir() => return Some(true),
                Err(error) if !is_missing(&error) => is_known = false,
                _ => {}
            }
        }
        is_known.then_some(false)
    }

    /// The processes, and whether these are all.
    pub(super) fn pids(&self) -> (Vec<u32>, bool) {
        let Ok(entries) = fs::read_dir(&self.processes) else {
            return (Vec::new(), false);
        };
        let mut is_complete = true;
        let mut pids = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => pids.extend(
                    entry
                        .file_name()
                        .to_str()
                        .and_then(|name| name.parse::<u32>().ok()),
                ),
                Err(_) => is_complete = false,
            }
        }
        pids.sort_unstable();
        (pids, is_complete)
    }

    pub(super) fn stat(&self, pid: u32) -> Option<Stat> {
        Stat::parse(&self.read(pid, "stat")?.0)
    }

    pub(super) fn user(&self, pid: u32) -> Option<u32> {
        let (user, _) = process::parse_users(&self.read(pid, "status")?.0)?;
        Some(user)
    }

    pub(super) fn process(&self, pid: u32) -> Option<Process> {
        Some(Process {
            stat: self.stat(pid)?,
            user: self.user(pid)?,
        })
    }

    pub(super) fn mappings(&self, pid: u32) -> Option<Mappings> {
        let (text, is_complete) = self.read(pid, "maps")?;
        Some(Mappings {
            files: text.lines().filter_map(Mapping::parse).collect(),
            is_complete,
        })
    }

    pub(super) fn look_up(&self, path: &str) -> Target {
        let path = Path::new(path.trim_start_matches('/'));
        if path
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Target::Unknown;
        }
        match fs::metadata(self.root.join(path)) {
            Ok(metadata) => Target::File {
                device: metadata.dev(),
                inode: metadata.ino(),
            },
            Err(error) if error.kind() == ErrorKind::NotFound => Target::Missing,
            Err(_) => Target::Unknown,
        }
    }

    /// A file of a process, and whether that is all of it; if not, only its
    /// whole lines. `None` if the process has ended.
    fn read(&self, pid: u32, name: &str) -> Option<(String, bool)> {
        let path = self.processes.join(pid.to_string()).join(name);
        let limit = u64::try_from(self.max_bytes).ok()?;
        let mut bytes = Vec::new();
        let file = File::open(path).ok()?;
        file.take(limit + 1).read_to_end(&mut bytes).ok()?;
        let is_complete = bytes.len() <= self.max_bytes;
        if !is_complete {
            bytes.truncate(self.max_bytes);
            let end = bytes.iter().rposition(|&byte| byte == b'\n');
            bytes.truncate(end.map_or(0, |index| index + 1));
        }
        Some((String::from_utf8_lossy(&bytes).into_owned(), is_complete))
    }
}

fn is_missing(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}
