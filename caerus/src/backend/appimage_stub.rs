//! Stand-in for `appimage.rs` when the `appimage` feature is off. Exports
//! the same names so `window.rs`/`workflows.rs` need no feature-gating of
//! their own, mirroring `flatpak_stub.rs`.

#[derive(Clone, Default)]
pub struct AppImageStore;

impl AppImageStore {
    pub fn new() -> Self {
        Self
    }

    #[allow(dead_code)]
    pub fn list(&self) -> gio::ListStore {
        gio::ListStore::new::<glib::Object>()
    }
}
