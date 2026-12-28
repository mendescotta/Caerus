// SPDX-License-Identifier: GPL-3.0-or-later
//! Stand-in for `ui::discover_flatpak` when the `flatpak` feature is off, so
//! Discover and the window need no cfg of their own. `flatpak_available()` is
//! then always false, so no source is ever made.
use super::discover_items::{Entry, FlatpakKey, OfferKey};
use super::store_parts::AppPage;
use crate::backend::flatpak::FlatpakStore;
use crate::backend::flatpak_session::FlatpakScope;
use crate::backend::session::Session;
use std::cell::Cell;
use std::rc::Rc;

pub(crate) struct FlatpakSource {
    empty: gtk::Box,
}

impl FlatpakSource {
    pub(crate) fn new(
        _store: FlatpakStore,
        _session: Rc<dyn Session>,
        _scope: Rc<Cell<FlatpakScope>>,
    ) -> Rc<Self> {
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

    pub(crate) fn guard_system_actions(
        &self,
        _try_begin: impl Fn() -> bool + 'static,
        _end: impl Fn() + 'static,
    ) {
    }

    pub(crate) fn entries(&self) -> Vec<Entry> {
        Vec::new()
    }

    pub(crate) fn recent(&self) -> Vec<OfferKey> {
        Vec::new()
    }

    pub(super) fn fill(self: &Rc<Self>, _page: &AppPage, _wanted: &FlatpakKey) -> bool {
        false
    }
}
