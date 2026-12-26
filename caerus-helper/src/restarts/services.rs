// SPDX-License-Identifier: GPL-3.0-or-later
use super::Environment;
use super::environment::Process;
use caerus_core::event::{is_service, is_service_folder};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// How many parents of a process are looked at.
const MAX_PARENTS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Service {
    /// As configured, not where a link leads.
    pub folder: String,
    pub name: String,
    /// Whether `sv` in this folder reaches it.
    pub is_supervised: bool,
}

/// The services that run, by their pid. Only the first folder that exists is
/// supervised, and one that has two names counts once.
pub fn find(folders: &[PathBuf]) -> BTreeMap<u32, Service> {
    let mut services = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for folder in folders {
        let Ok(real) = fs::canonicalize(folder) else {
            continue;
        };
        let is_supervised = seen.is_empty();
        if !seen.insert(real.clone()) {
            continue;
        }
        let Some(folder) = folder.to_str().filter(|folder| is_service_folder(folder)) else {
            continue;
        };
        // One that cannot be read has no services for us.
        for entry in fs::read_dir(real).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(pid) = read_pid(&entry.path()).filter(|_| is_service(&name)) {
                services.entry(pid).or_insert(Service {
                    folder: folder.into(),
                    name,
                    is_supervised,
                });
            }
        }
    }
    services
}

/// `None` if the service is down.
fn read_pid(service: &Path) -> Option<u32> {
    let pid = fs::read_to_string(service.join("supervise/pid")).ok()?;
    pid.trim().parse().ok().filter(|&pid| pid > 1)
}

/// The service that a process belongs to: it or a parent, as long as neither
/// the user nor the session changes. What a display manager starts for a user
/// is no longer part of the display manager.
pub(super) fn owner<'a>(
    pid: u32,
    services: &'a BTreeMap<u32, Service>,
    environment: &Environment,
) -> Option<&'a Service> {
    let mut pid = pid;
    let mut process = None::<Process>;
    for _ in 0..=MAX_PARENTS {
        if let Some(service) = services.get(&pid) {
            return Some(service);
        }
        let child = match process {
            Some(child) => child,
            None => environment.process(pid)?,
        };
        let parent_pid = child.stat.parent;
        if child.stat.session == pid || parent_pid <= 1 {
            return None;
        }
        let parent = environment.process(parent_pid)?;
        if parent.user != child.user || parent.stat.session != child.stat.session {
            return None;
        }
        pid = parent_pid;
        process = Some(parent);
    }
    None
}
