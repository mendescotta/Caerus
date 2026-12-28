// SPDX-License-Identifier: GPL-3.0-or-later
//! Stand-in for `ui::discover_appimage` when the `appimage` feature is off, so
//! Discover needs no cfg of its own. No source is ever made then.
use super::discover_items::{AppKey, Entry, OfferKey};
use super::store_parts::AppPage;
use std::rc::Rc;

pub(super) fn show_icon(_image: &gtk::Image, _size: i32, _key: &str) {}

pub(crate) struct AppImageSource {
    empty: gtk::Box,
}

impl AppImageSource {
    pub(crate) fn new() -> Rc<Self> {
        Rc::new(Self {
            empty: gtk::Box::new(gtk::Orientation::Horizontal, 0),
        })
    }

    pub(crate) fn status(&self) -> &gtk::Box {
        &self.empty
    }

    pub(crate) fn tools(&self) -> &gtk::Box {
        &self.empty
    }

    pub(crate) fn connect_changed(&self, _changed: impl Fn() + 'static) {}

    pub(crate) fn activate(self: &Rc<Self>) {}

    pub(crate) fn entries(&self) -> Vec<Entry> {
        Vec::new()
    }

    pub(super) fn follow(&self, _key: &AppKey) -> Option<OfferKey> {
        None
    }

    pub(super) fn fill(self: &Rc<Self>, _page: &AppPage, _wanted: &AppKey) -> bool {
        false
    }
}
