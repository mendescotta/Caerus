//! Stand-in for `ui::firmware_page` when the `firmware` feature is off, so
//! `workflows.rs` needs no cfg of its own. The page never reports itself
//! available, so its navigation button stays hidden.
use gtk::prelude::*;

pub struct FirmwarePage {
    widget: gtk::Box,
}

impl FirmwarePage {
    pub fn new() -> Self {
        Self {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0),
        }
    }

    pub fn is_installing(&self) -> bool {
        false
    }

    pub fn connect_available(&self, _callback: impl Fn() + 'static) {}

    pub fn start_probe(&self) {}

    pub fn widget(&self) -> &gtk::Widget {
        self.widget.upcast_ref()
    }
}
