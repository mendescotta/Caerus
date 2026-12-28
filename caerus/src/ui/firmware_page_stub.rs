// SPDX-License-Identifier: GPL-3.0-or-later
//! Stand-in for `ui::firmware_page` when the `firmware` feature is off, so
//! `workflows.rs` needs no cfg of its own. The page never reports itself
//! available, so its navigation button stays hidden.
use gtk::prelude::*;

pub(crate) struct FirmwarePage {
    widget: gtk::Box,
}

impl FirmwarePage {
    pub(crate) fn new() -> Self {
        Self {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0),
        }
    }

    pub(crate) fn is_installing(&self) -> bool {
        false
    }

    pub(crate) fn connect_available(&self, _callback: impl Fn() + 'static) {}

    pub(crate) fn start_probe(&self) {}

    pub(crate) fn widget(&self) -> &gtk::Widget {
        self.widget.upcast_ref()
    }
}
