// SPDX-License-Identifier: GPL-3.0-or-later
use super::Environment;
use super::environment::Target;
use caerus_core::process::Mapping;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

const MAX_PROCESSES: usize = 32_768;
const MAX_LIBRARY_BYTES: usize = 64 * 1024 * 1024;
/// What a library takes in memory besides its path, roughly.
const LIBRARY_BYTES: usize = 96;

/// The libraries of all processes.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub(super) processes: BTreeMap<u32, Libraries>,
    pub(super) has_kernel: bool,
    pub is_complete: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Libraries {
    /// When the process started.
    pub(super) start: u64,
    pub(super) files: BTreeSet<Library>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Library {
    pub(super) path: String,
    /// As the process has it.
    pub(super) device: String,
    pub(super) inode: u64,
    /// The device of the file at `path`, if it was the same file. A process in
    /// a container may have another one.
    pub(super) found_on: Option<u64>,
}

/// Remembers where paths lead: most processes use the same libraries.
pub(super) struct Lookup<'a> {
    environment: &'a Environment,
    known: HashMap<String, Target>,
}

impl<'a> Lookup<'a> {
    pub(super) fn new(environment: &'a Environment) -> Self {
        let known = HashMap::new();
        Self { environment, known }
    }

    pub(super) fn get(&mut self, path: &str) -> Target {
        if let Some(target) = self.known.get(path) {
            return *target;
        }
        let target = self.environment.look_up(path);
        self.known.insert(path.into(), target);
        target
    }
}

impl Snapshot {
    pub(super) fn incomplete() -> Self {
        Self::default()
    }

    pub(super) fn take(environment: &Environment, deadline: Instant) -> Self {
        let mut lookup = Lookup::new(environment);
        let mut processes = BTreeMap::new();
        let mut bytes = 0;
        let (pids, mut is_complete) = environment.pids();
        for pid in pids.into_iter().filter(|&pid| pid != environment.own_pid) {
            if processes.len() >= MAX_PROCESSES
                || bytes > MAX_LIBRARY_BYTES
                || Instant::now() >= deadline
            {
                is_complete = false;
                break;
            }
            // A process that has ended needs no restart.
            let Some(stat) = environment.stat(pid).filter(|stat| !stat.is_kernel_thread) else {
                continue;
            };
            let Some(mappings) = environment.mappings(pid) else {
                continue;
            };
            is_complete &= mappings.is_complete;
            // What is deleted by now is not our doing.
            let current = mappings
                .files
                .into_iter()
                .filter(|file| file.is_library() && !file.is_deleted);
            let files: BTreeSet<_> = current
                .map(|file| Library::new(file, &mut lookup))
                .collect();
            bytes += files
                .iter()
                .map(|file| file.path.len() + LIBRARY_BYTES)
                .sum::<usize>();
            if !files.is_empty() {
                let start = stat.start;
                processes.insert(pid, Libraries { start, files });
            }
        }
        Self {
            processes,
            has_kernel: environment.has_kernel() == Some(true),
            is_complete,
        }
    }

    /// How many processes with libraries there are.
    pub fn len(&self) -> usize {
        self.processes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.processes.is_empty()
    }
}

impl Library {
    fn new(mapping: Mapping, lookup: &mut Lookup) -> Self {
        let found_on = match lookup.get(&mapping.path) {
            Target::File { device, inode }
                if inode == mapping.inode && mapping.is_on_device(device) =>
            {
                Some(device)
            }
            _ => None,
        };
        Self {
            path: mapping.path,
            device: mapping.device,
            inode: mapping.inode,
            found_on,
        }
    }
}
