// SPDX-License-Identifier: GPL-3.0-or-later
//! What still uses files that a transaction replaced. Nothing is restarted here.
//!
//! Before the transaction, the libraries of every process are recorded. After
//! it, each is looked up again. Both scans have a time limit, since a file on a
//! dead network file system can block for ever.
mod compare;
mod environment;
mod scanner;
mod services;
mod snapshot;

pub use compare::Report;
pub use environment::Environment;
pub use scanner::Scanner;
pub use services::{Service, find as find_services};
pub use snapshot::Snapshot;
