//! Stand-in for `backend::flatpak` when the `flatpak` feature is off, so
//! callers (window.rs, workflows.rs) need no cfg of their own: the type
//! exists and `flatpak_available()` always reports false, so `FlatpakStore`
//! is referenced but never actually constructed at runtime.
pub struct FlatpakStore;

impl FlatpakStore {
    pub fn new() -> Self {
        Self
    }
}

pub fn flatpak_available() -> bool {
    false
}
