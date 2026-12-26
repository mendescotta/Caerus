// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers the package store from libxbps, on a thread of its own.

pub mod copies;
pub mod details;
pub mod inventory;
pub mod preview;

use crate::backend::package_store::{Cmd, LoadResult};
use crate::startup;
use caerus_xbps::Handle;
use inventory::Inventory;
use std::sync::mpsc::{Receiver, Sender};

pub use caerus_xbps::compare_versions;

pub(super) fn run_worker(commands: Receiver<Cmd>, results: Sender<LoadResult>) {
    let mut worker = Worker::default();
    for command in commands {
        match command {
            Cmd::Reload => {
                startup::trace("XBPS cached metadata load started");
                let result = worker.reload();
                startup::trace("XBPS cached metadata load completed");
                answer(&results, result);
            }
            Cmd::GetDeps(name, reply) => answer(&reply, worker.ask(|h| details::needs(h, &name))),
            Cmd::GetRdeps(name, reply) => {
                answer(&reply, worker.ask(|h| details::needed_by(h, &name)));
            }
            Cmd::GetFiles(name, reply) => answer(&reply, worker.ask(|h| details::files(h, &name))),
            Cmd::GetExtraInfo(name, reply) => {
                let info = worker.ask(|h| details::extra_info(h, &name, &worker.last));
                answer(&reply, info);
            }
            Cmd::GetMissingDeps(name, states, reply) => {
                answer(&reply, worker.ask(|h| details::missing(h, &name, &states)));
            }
            Cmd::GetRdepsTransitiveMany(names, reply) => {
                answer(&reply, worker.ask(|h| details::all_needed_by(h, &names)));
            }
            Cmd::PreviewTransaction(operations, reply) => {
                answer(&reply, preview::preview(None, &operations));
            }
            Cmd::Shutdown => break,
        }
    }
}

fn answer<T>(reply: &Sender<T>, value: T) {
    // The window that asked may be closed by now.
    let _ = reply.send(value);
}

#[derive(Default)]
struct Worker {
    handle: Option<Handle>,
    last: Inventory,
}

impl Worker {
    fn reload(&mut self) -> LoadResult {
        // Ends the old handle before the new one opens.
        self.handle = None;
        match Handle::open(None) {
            Ok(handle) => inventory::load(self.handle.insert(handle), &mut self.last),
            Err(error) => LoadResult::Err(format!("xbps_init failed: {error}")),
        }
    }

    fn ask<T>(&self, question: impl FnOnce(&Handle) -> Option<T>) -> Option<T> {
        question(self.handle.as_ref()?)
    }
}
