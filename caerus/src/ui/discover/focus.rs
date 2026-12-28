// SPDX-License-Identifier: GPL-3.0-or-later
//! Keeping the keyboard focus when buttons are rebuilt.
use gtk::glib;
use gtk::prelude::*;

/// Where the focus is among the children of `parent`.
pub(super) fn focused_position(parent: &gtk::Box) -> Option<u32> {
    let focused = parent.focus_child()?;
    let children = parent.observe_children();
    let position = children
        .iter::<glib::Object>()
        .flatten()
        .position(|child| child == focused)?;
    u32::try_from(position).ok()
}

/// The label of the focused button in `parent`.
pub(super) fn focused_label(parent: &gtk::Box) -> Option<glib::GString> {
    parent
        .focus_child()?
        .downcast::<gtk::Button>()
        .ok()?
        .label()
}

/// Focuses the button with `label`: others can come and go before it. When
/// its label changed, the one at `position`.
pub(super) fn focus_button(parent: &gtk::Box, label: Option<&str>, position: Option<u32>) {
    let children = parent.observe_children();
    let same = children
        .iter::<glib::Object>()
        .flatten()
        .filter_map(|child| child.downcast::<gtk::Button>().ok())
        .find(|button| label.is_some() && button.label().as_deref() == label);
    match same {
        Some(button) => {
            button.grab_focus();
        }
        None => focus_position(parent, position),
    }
}

pub(super) fn focus_position(parent: &gtk::Box, position: Option<u32>) {
    let child = position.and_then(|position| parent.observe_children().item(position));
    if let Some(child) = child.and_downcast::<gtk::Widget>() {
        child.grab_focus();
    }
}
