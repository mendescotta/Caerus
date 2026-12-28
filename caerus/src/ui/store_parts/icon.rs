// SPDX-License-Identifier: GPL-3.0-or-later
//! Icons, with a symbolic one where an app has none.
use gtk::prelude::*;

pub(crate) fn symbolic_or_fallback(name: &str) -> &str {
    let present = gtk::gdk::Display::default()
        .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(name));
    if present {
        name
    } else {
        "package-x-generic-symbolic"
    }
}

/// Shows `image` as a symbol in the middle of `size` pixels, for
/// an app without an icon of its own.
pub(crate) fn set_icon_tile(image: &gtk::Image, size: i32, symbol: &str) {
    image.set_size_request(size, size);
    image.set_icon_name(Some(symbolic_or_fallback(symbol)));
    image.set_pixel_size(size / 2);
}

/// Makes `image` a plain icon of `size` pixels again. Grids reuse their
/// cards, so call it before showing an app's own icon.
pub(crate) fn clear_icon_tile(image: &gtk::Image, size: i32) {
    image.set_size_request(-1, -1);
    image.set_pixel_size(size);
    // No longer waiting for a downloaded icon.
    image.set_widget_name("");
}
