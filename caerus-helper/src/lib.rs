// SPDX-License-Identifier: GPL-3.0-or-later
//! Runs as root for the GUI, which starts it with pkexec and sends it commands.
#![forbid(unsafe_code)]

pub mod apk_guard;
pub mod apk_keys;
pub mod apk_repositories;
pub mod client;
mod error;
pub mod files;
pub mod output;
pub mod pending;
pub mod program;
pub mod restarts;
pub mod review;
pub mod session;
pub mod sync;
pub mod system;
pub mod trusted;
pub mod xbps_repositories;

pub use error::Error;
