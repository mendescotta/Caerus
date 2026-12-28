//! Stand-in for `ui::appimage_page` when the `appimage` feature is off.
//! Mirrors `discover_flatpak_stub.rs`.
use crate::backend::appimage::AppImageStore;
use gtk::prelude::*;

pub struct AppImagePage {
    widget: gtk::Box,
}

impl AppImagePage {
    pub fn new(_store: AppImageStore) -> Self {
        Self {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0),
        }
    }

    pub fn widget(&self) -> &gtk::Widget {
        self.widget.upcast_ref()
    }

    pub fn set_narrow(&self, _narrow: bool) {}

    pub fn handle_escape(&self) -> bool {
        false
    }

    pub fn focus_search(&self) {}
}
