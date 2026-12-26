// SPDX-License-Identifier: GPL-3.0-or-later
use super::environment::Target;
use super::services::{self, Service};
use super::snapshot::{Libraries, Lookup};
use super::{Environment, Snapshot};
use caerus_core::event::Restart;
use caerus_core::process::{self, Mapping};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

/// How many programs are named.
const MAX_PROGRAMS: usize = 200;
/// Below are the users of services.
const FIRST_PERSON: u32 = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub services: BTreeSet<Service>,
    /// Names and pids.
    pub programs: Vec<(String, u32)>,
    /// How many processes of the user need it.
    pub session: u32,
    pub needs_reboot: bool,
    pub is_complete: bool,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            services: BTreeSet::new(),
            programs: Vec::new(),
            session: 0,
            needs_reboot: false,
            is_complete: true,
        }
    }
}

impl Report {
    pub(super) fn incomplete() -> Self {
        Self {
            is_complete: false,
            ..Self::default()
        }
    }

    pub(super) fn new(environment: &Environment, before: &Snapshot, deadline: Instant) -> Self {
        let has_kernel = environment.has_kernel();
        let mut report = Self {
            needs_reboot: before.has_kernel && has_kernel == Some(false),
            is_complete: before.is_complete && has_kernel.is_some(),
            ..Self::default()
        };
        let services = services::find(&environment.services);
        let mut lookup = Lookup::new(environment);
        for (&pid, libraries) in &before.processes {
            if Instant::now() >= deadline {
                report.is_complete = false;
                break;
            }
            // Another process may have got its pid.
            let stat = environment.stat(pid);
            let Some(stat) = stat.filter(|stat| stat.start == libraries.start) else {
                continue;
            };
            let Some(mappings) = environment.mappings(pid) else {
                continue;
            };
            report.is_complete &= mappings.is_complete;
            if uses_old_file(libraries, &mappings.files, &mut lookup) {
                report.add(environment, &services, pid, &stat.name);
            }
        }
        report
    }

    fn add(
        &mut self,
        environment: &Environment,
        services: &BTreeMap<u32, Service>,
        pid: u32,
        name: &str,
    ) {
        let is_own = |&user: &u32| user >= FIRST_PERSON && Some(user) == environment.user;
        if let Some(service) = services::owner(pid, services, environment) {
            self.services.insert(service.clone());
        } else if environment.user(pid).as_ref().is_some_and(is_own) {
            self.session += 1;
        } else if self.programs.len() < MAX_PROGRAMS {
            self.programs.push((process::printable_name(name), pid));
        } else {
            self.is_complete = false;
        }
    }

    pub fn restarts(self) -> Vec<Restart> {
        let services = self.services.into_iter().map(|service| Restart::Service {
            manager: match service.is_supervised {
                true => "runit".into(),
                false => "runit-inactive".into(),
            },
            name: service.name,
            folder: service.folder,
        });
        let programs = self.programs.into_iter();
        let programs = programs.map(|(name, pid)| Restart::Program { name, pid });
        let session = (self.session > 0).then_some(Restart::Session(self.session));
        let reboot = self.needs_reboot.then_some(Restart::Reboot);
        let incomplete = (!self.is_complete).then_some(Restart::Incomplete);
        let others = [session, reboot, incomplete].into_iter().flatten();
        services.chain(programs).chain(others).collect()
    }
}

/// Whether a process still has a library that is no longer at its path. It is
/// found by its inode, as a package may have renamed it. A process that has
/// let go of it, or started anew, is fine.
fn uses_old_file(before: &Libraries, now: &[Mapping], lookup: &mut Lookup) -> bool {
    let mut is_deleted = HashMap::new();
    for file in now {
        *is_deleted.entry((&*file.device, file.inode)).or_default() |= file.is_deleted;
    }
    before.files.iter().any(|library| {
        let Some(&is_deleted) = is_deleted.get(&(&*library.device, library.inode)) else {
            return false;
        };
        let is_replaced = |device| match lookup.get(&library.path) {
            Target::Missing => true,
            Target::Unknown => false,
            Target::File { device: d, inode } => (d, inode) != (device, library.inode),
        };
        is_deleted || library.found_on.is_some_and(is_replaced)
    })
}
