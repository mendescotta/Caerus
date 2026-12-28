// SPDX-License-Identifier: GPL-3.0-or-later
//! Unifies privileged (`Transaction`, pkexec + `caerus-helper`) and
//! unprivileged (`FlatpakSession`, user-scope `flatpak` subprocess) command
//! execution behind one dyn-safe interface, so UI code (apply dialog, repo
//! manager) doesn't need to know which backend it's driving.
use crate::backend::transaction::DisconnectReason;

pub trait Session {
    fn connect_log(&self, f: Box<dyn Fn(&str)>) -> u64;
    fn disconnect_log(&self, id: u64);
    fn connect_disconnected(&self, f: Box<dyn Fn(DisconnectReason)>) -> u64;
    fn disconnect_disconnected(&self, id: u64);
    fn run_batch(&self, commands: Vec<String>, on_finished: Box<dyn FnOnce(bool)>);
    /// Whether a batch can wait on a polkit prompt before it does anything,
    /// so the apply dialog opens on "Waiting for authorization…".
    fn may_need_authorization(&self) -> bool {
        true
    }
}

pub use caerus_core::flatpak::Scope as FlatpakScope;
