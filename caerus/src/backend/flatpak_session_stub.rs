// SPDX-License-Identifier: GPL-3.0-or-later
//! Stand-in for `backend::flatpak_session` when the `flatpak` feature is
//! off. `FlatpakScope` (re-exported from `backend::session`, the
//! always-compiled module that owns its persisted-format `key()`/`parse()`)
//! still needs to round-trip through window-state.conf unconditionally;
//! `FlatpakSession` is never constructed at runtime (nothing calls
//! `flatpak_available()` true), so its `Session` impl is unreachable
//! scaffolding only.
pub use crate::backend::session::FlatpakScope;
use crate::backend::session::Session;
use crate::backend::transaction::DisconnectReason;

pub struct FlatpakSession;

impl FlatpakSession {
    pub fn new(_scope: FlatpakScope) -> Self {
        Self
    }
}

impl Session for FlatpakSession {
    fn connect_log(&self, _f: Box<dyn Fn(&str)>) -> u64 {
        0
    }
    fn disconnect_log(&self, _id: u64) {}
    fn connect_disconnected(&self, _f: Box<dyn Fn(DisconnectReason)>) -> u64 {
        0
    }
    fn disconnect_disconnected(&self, _id: u64) {}
    fn run_batch(&self, _commands: Vec<String>, _on_finished: Box<dyn FnOnce(bool)>) {}
}
