//! Stand-in for `ui::flatpak_page` when the `flatpak` feature is off.
//! `workflows.rs` always threads an `Option<FlatpakPage>` through its
//! nav/stack wiring; this keeps that code cfg-free. `flatpak_available()`
//! (backend::flatpak's stub) always returns false, so `FlatpakPage::new`
//! is referenced but never actually constructed at runtime.
use crate::backend::flatpak::FlatpakStore;
use crate::backend::flatpak_session::FlatpakScope;
use crate::backend::session::Session;
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

pub struct FlatpakPage {
    widget: gtk::Box,
}

impl FlatpakPage {
    pub fn new(
        _store: FlatpakStore,
        _system_session: Rc<dyn Session>,
        _scope: Rc<Cell<FlatpakScope>>,
    ) -> Self {
        Self {
            widget: gtk::Box::new(gtk::Orientation::Vertical, 0),
        }
    }

    pub fn guard_system_actions(
        &self,
        _try_begin: impl Fn() -> bool + 'static,
        _end: impl Fn() + 'static,
    ) {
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
