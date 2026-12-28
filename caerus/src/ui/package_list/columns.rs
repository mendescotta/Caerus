// SPDX-License-Identifier: GPL-3.0-or-later
//! The columns of the package table: what each shows and how it sorts.
use super::{marks, pkg_of, Inner};
use crate::backend::package::{
    pkg_format_size, pkg_state_icon, pkg_state_tooltip, Package, PkgMark, PkgState,
};
use crate::backend::package_store::PackageStore;
use crate::ui::dialog_util::{expect_item_child, label_cell};
use gtk::prelude::*;
use std::cmp::Ordering;
use std::rc::Rc;

const NO_VALUE: &str = "\u{2014}";

/// Every column, in the order they first appear in. The ids are the keys the
/// layout is saved under.
pub(super) fn all(
    inner: &Rc<Inner>,
    selection: &gtk::MultiSelection,
) -> [gtk::ColumnViewColumn; 9] {
    [
        check(inner),
        icon(),
        name(inner, selection),
        description(),
        installed_version(),
        available_version(),
        state(),
        size("install-size", "Installed Size", |p| p.install_size),
        size("download-size", "Download Size", |p| p.download_size),
    ]
}

fn column(
    id: &str,
    title: &str,
    width: i32,
    setup: impl Fn(&gtk::ListItem) + 'static,
    bind: impl Fn(&gtk::ListItem) + 'static,
) -> gtk::ColumnViewColumn {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            setup(item);
        }
    });
    factory.connect_bind(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            bind(item);
        }
    });
    let column = gtk::ColumnViewColumn::new(Some(title), Some(factory));
    column.set_id(Some(id));
    column.set_fixed_width(width);
    column.set_resizable(!title.is_empty());
    column
}

fn text_column(
    id: &str,
    title: &str,
    width: i32,
    show: impl Fn(&gtk::Label, &Package) + 'static,
) -> gtk::ColumnViewColumn {
    column(id, title, width, label_cell, move |item| fill(item, &show))
}

/// Shows the package of `item` in its widget.
fn fill<W: IsA<gtk::Widget>>(item: &gtk::ListItem, show: impl Fn(&W, &Package)) {
    let Some(package) = item.item().map(|object| pkg_of(&object)) else {
        return;
    };
    let Some(widget) = expect_item_child::<W>(item) else {
        return;
    };
    show(&widget, &package.pkg());
}

fn sort_by(
    column: &gtk::ColumnViewColumn,
    compare: impl Fn(&Package, &Package) -> Ordering + 'static,
) {
    let sorter = gtk::CustomSorter::new(move |a, b| {
        let (a, b) = (pkg_of(a), pkg_of(b));
        let order = compare(&a.pkg(), &b.pkg());
        order.into()
    });
    column.set_sorter(Some(&sorter));
}

fn by_name(a: &Package, b: &Package) -> Ordering {
    a.name.to_lowercase().cmp(&b.name.to_lowercase())
}

/// What needs attention first.
fn by_state(a: &Package, b: &Package) -> Ordering {
    let rank = |p: &Package| match p.state {
        PkgState::Broken => 0,
        _ if p.mark != PkgMark::None => 1,
        PkgState::Upgradable => 2,
        PkgState::OnHold => 3,
        PkgState::Installed => 4,
        PkgState::NotInstalled => 5,
    };
    rank(a).cmp(&rank(b)).then_with(|| by_name(a, b))
}

/// APK has no version comparison to offer, so there these columns do not sort.
#[cfg(not(feature = "apk"))]
fn sort_by_version(column: &gtk::ColumnViewColumn, version: fn(&Package) -> Option<&str>) {
    sort_by(column, move |a, b| match (version(a), version(b)) {
        (Some(a), Some(b)) => crate::backend::package_store::compare_versions(a, b),
        (a, b) => a.is_some().cmp(&b.is_some()),
    });
}

fn check(inner: &Rc<Inner>) -> gtk::ColumnViewColumn {
    let store = inner.store.clone();
    let inner = inner.clone();
    column(
        "check",
        "",
        32,
        move |item| {
            item.set_activatable(false);
            let check = gtk::CheckButton::new();
            check.set_halign(gtk::Align::Center);
            // Weak: the item owns the checkbox, which owns this handler.
            let item_weak = item.downgrade();
            let inner = inner.clone();
            check.connect_toggled(move |check| {
                let item = item_weak.upgrade().and_then(|item| item.item());
                let Some(package) = item.map(|object| pkg_of(&object)) else {
                    return;
                };
                // Bind and revert set the box to match the model; a
                // toggle that already agrees with the mark is one of
                // those, not the user, and there is nothing to change.
                if check.is_active() == (package.pkg().mark != PkgMark::None) {
                    return;
                }
                marks::on_checkbox_toggled(check, &item_weak, &package, &inner);
            });
            item.set_child(Some(&check));
        },
        move |item| fill(item, |check, package| show_check(check, package, &store)),
    )
}

fn show_check(check: &gtk::CheckButton, p: &Package, store: &PackageStore) {
    let would_remove = p.mark == PkgMark::None
        && p.state != PkgState::Upgradable
        && p.state != PkgState::NotInstalled;
    let candidates_blocked =
        p.mark == PkgMark::None && !would_remove && !store.allows_mark(PkgMark::Install);
    let removal_blocked = p.essential && would_remove;
    check.update_property(&[gtk::accessible::Property::Label(&format!(
        "{}: {}",
        p.name,
        pkg_state_tooltip(p.state, p.mark)
    ))]);
    check.set_active(p.mark != PkgMark::None);
    check.set_sensitive(!removal_blocked && !candidates_blocked);
    check.set_tooltip_text(if removal_blocked {
        Some("Essential package — cannot be marked for removal")
    } else if candidates_blocked {
        Some("Repository inventory incomplete. Sync or reload to retry.")
    } else {
        None
    });
}

fn icon() -> gtk::ColumnViewColumn {
    let column = column(
        "icon",
        "",
        28,
        |item| item.set_child(Some(&gtk::Image::new())),
        |item| {
            fill(item, |image: &gtk::Image, p| {
                match pkg_state_icon(p.state, p.mark) {
                    Some(icon) => {
                        image.set_icon_name(Some(icon));
                        image.set_tooltip_text(Some(pkg_state_tooltip(p.state, p.mark)));
                    }
                    None => image.clear(),
                }
            });
        },
    );
    sort_by(&column, by_state);
    column
}

fn name(inner: &Rc<Inner>, selection: &gtk::MultiSelection) -> gtk::ColumnViewColumn {
    let inner = inner.clone();
    let selection = selection.clone();
    let setup = move |item: &gtk::ListItem| {
        label_cell(item);
        let Some(label) = item.child() else { return };
        let gesture = gtk::GestureClick::new();
        gesture.set_button(gtk::gdk::BUTTON_SECONDARY);
        // Weak: the item owns the label, which owns this gesture.
        let item = item.downgrade();
        let inner = inner.clone();
        let selection = selection.clone();
        gesture.connect_pressed(move |gesture, _, x, y| {
            let Some(item) = item.upgrade().filter(|item| item.item().is_some()) else {
                return;
            };
            let position = item.position();
            if !selection.is_selected(position) || selection.selection().size() <= 1 {
                selection.select_item(position, true);
            }
            let selected = super::selected_packages(&selection);
            let Some(widget) = gesture.widget() else {
                return;
            };
            marks::show_context_menu(&widget, x, y, &inner, selected);
        });
        label.add_controller(gesture);
    };
    let column = column("name", "Package", 200, setup, |item| {
        fill(item, |label: &gtk::Label, p| {
            label.set_text(&p.name);
            label.set_tooltip_text(Some(&format!("{}\n{}", p.name, p.short_desc)));
            set_class(label, "pkg-marked", p.mark != PkgMark::None);
        });
    });
    sort_by(&column, by_name);
    column
}

fn set_class(label: &gtk::Label, class: &str, on: bool) {
    if on {
        label.add_css_class(class);
    } else {
        label.remove_css_class(class);
    }
}

fn description() -> gtk::ColumnViewColumn {
    let setup = |item: &gtk::ListItem| {
        label_cell(item);
        if let Some(label) = item.child() {
            label.add_css_class("dim-label");
        }
    };
    let column = column("description", "Description", 320, setup, |item| {
        fill(item, |label: &gtk::Label, p| {
            label.set_text(&p.short_desc);
            label.set_tooltip_text(Some(&p.short_desc));
        });
    });
    column.set_expand(true);
    sort_by(&column, |a, b| {
        let (a, b) = (a.short_desc.to_lowercase(), b.short_desc.to_lowercase());
        a.cmp(&b)
    });
    column
}

fn installed_version() -> gtk::ColumnViewColumn {
    let column = text_column("installed", "Installed", 110, |label, p| {
        label.set_text(p.version_installed.as_deref().unwrap_or(NO_VALUE));
    });
    #[cfg(not(feature = "apk"))]
    sort_by_version(&column, |p| p.version_installed.as_deref());
    column
}

fn available_version() -> gtk::ColumnViewColumn {
    let column = text_column("available", "Available", 110, |label, p| {
        let available = p.version_available.as_deref().unwrap_or(NO_VALUE);
        if p.candidate_stale {
            label.set_text(&format!("{available} (cached)"));
            label.set_tooltip_text(Some("Cached candidate from an unavailable repository"));
        } else {
            label.set_text(available);
            label.set_tooltip_text(p.version_available.as_deref());
        }
        set_class(label, "pkg-upgradable", p.state == PkgState::Upgradable);
    });
    #[cfg(not(feature = "apk"))]
    sort_by_version(&column, |p| p.version_available.as_deref());
    column
}

fn state() -> gtk::ColumnViewColumn {
    let column = text_column("state", "State", 116, |label, p| {
        label.set_text(match p.mark {
            PkgMark::Install => "Install queued",
            PkgMark::Upgrade => "Upgrade queued",
            PkgMark::Remove => "Remove queued",
            PkgMark::Purge => "Purge queued",
            PkgMark::None => match p.state {
                PkgState::Installed => "Installed",
                PkgState::NotInstalled => "Available",
                PkgState::Upgradable => "Update available",
                PkgState::OnHold => "Held",
                PkgState::Broken => "Broken",
            },
        });
        label.set_tooltip_text(Some(pkg_state_tooltip(p.state, p.mark)));
    });
    sort_by(&column, by_state);
    column
}

fn size(id: &str, title: &str, bytes: fn(&Package) -> u64) -> gtk::ColumnViewColumn {
    let column = text_column(id, title, 110, move |label, p| match bytes(p) {
        0 => label.set_text(NO_VALUE),
        size => label.set_text(&pkg_format_size(size)),
    });
    sort_by(&column, move |a, b| bytes(a).cmp(&bytes(b)));
    column
}
