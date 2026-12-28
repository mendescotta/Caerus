// SPDX-License-Identifier: GPL-3.0-or-later
//! Stand-in for `backend::flatpak` when the `flatpak` feature is off, so
//! callers (window, workflows) need no cfg of their own: the type
//! exists and `flatpak_available()` always reports false, so `FlatpakStore`
//! is referenced but never actually constructed at runtime.
use crate::backend::flatpak_session::FlatpakScope;

pub struct FlatpakStore;

impl FlatpakStore {
    pub fn new(_initial_scope: FlatpakScope) -> Self {
        Self
    }
}

pub fn flatpak_available() -> bool {
    false
}
