// SPDX-License-Identifier: GPL-3.0-or-later
//! One row of the list: a package with its icon, versions and button.
use super::UpdatesPage;
use crate::backend::package::{pkg_format_size, Package, PackageObject};
use crate::ui::widgets::{status_pill, PillKind};
use gio::prelude::*;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;

pub(super) type IconCache = RefCell<HashMap<String, (Option<gio::Icon>, Option<glib::GString>)>>;

/// Row children in append order; `parts` walks them back out.
pub(super) struct RowParts {
    pub(super) check: gtk::CheckButton,
    icon: gtk::Image,
    name: gtk::Label,
    desc: gtk::Label,
    versions: gtk::Label,
    size: gtk::Label,
    held: gtk::Label,
    pub(super) upgrade: gtk::Button,
}

pub(super) fn build_row() -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.add_css_class("update-row");
    let check = gtk::CheckButton::new();
    check.set_valign(gtk::Align::Center);
    row.append(&check);
    let icon = gtk::Image::from_icon_name("package-x-generic-symbolic");
    icon.set_pixel_size(32);
    row.append(&icon);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let name = gtk::Label::new(None);
    name.set_xalign(0.0);
    name.add_css_class("heading");
    let desc = gtk::Label::new(None);
    desc.set_xalign(0.0);
    desc.set_ellipsize(gtk::pango::EllipsizeMode::End);
    desc.add_css_class("dim-label");
    text.append(&name);
    text.append(&desc);
    row.append(&text);
    let versions = gtk::Label::new(None);
    versions.set_valign(gtk::Align::Center);
    versions.add_css_class("monospace");
    row.append(&versions);
    let size = gtk::Label::new(None);
    size.set_valign(gtk::Align::Center);
    size.set_width_chars(9);
    size.set_xalign(1.0);
    size.add_css_class("dim-label");
    row.append(&size);
    row.append(&status_pill("Held", PillKind::Held));
    let upgrade = gtk::Button::from_icon_name("software-update-available-symbolic");
    upgrade.add_css_class("flat");
    upgrade.set_valign(gtk::Align::Center);
    upgrade.set_tooltip_text(Some("Upgrade only this package"));
    row.append(&upgrade);
    row
}

pub(super) fn parts(root: &gtk::Box) -> Option<RowParts> {
    let check = root.first_child()?.downcast::<gtk::CheckButton>().ok()?;
    let icon_widget = check.next_sibling()?;
    let icon = icon_widget.clone().downcast::<gtk::Image>().ok()?;
    let text = icon_widget.next_sibling()?;
    let name = text.first_child()?.downcast::<gtk::Label>().ok()?;
    let desc = name.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let versions_widget = text.next_sibling()?;
    let versions = versions_widget.clone().downcast::<gtk::Label>().ok()?;
    let size_widget = versions_widget.next_sibling()?;
    let size = size_widget.clone().downcast::<gtk::Label>().ok()?;
    let held_widget = size_widget.next_sibling()?;
    let held = held_widget.clone().downcast::<gtk::Label>().ok()?;
    let upgrade = held_widget.next_sibling()?.downcast::<gtk::Button>().ok()?;
    Some(RowParts {
        check,
        icon,
        name,
        desc,
        versions,
        size,
        held,
        upgrade,
    })
}

pub(super) fn package_of(item: &gtk::ListItem) -> Option<Package> {
    item.item()
        .and_downcast::<PackageObject>()
        .map(|object| object.pkg().clone())
}

impl UpdatesPage {
    pub(super) fn bind_row(&self, item: &gtk::ListItem) {
        let Some(row) = item.child().and_downcast::<gtk::Box>() else {
            return;
        };
        let (Some(row_parts), Some(pkg)) = (parts(&row), package_of(item)) else {
            return;
        };
        let held = pkg.is_held_back();
        row_parts.name.set_text(&pkg.name);
        row_parts.desc.set_text(&pkg.short_desc);
        row_parts.versions.set_text(&format!(
            "{} → {}",
            pkg.version_installed.as_deref().unwrap_or("—"),
            pkg.version_available.as_deref().unwrap_or("—")
        ));
        row_parts.size.set_text(&if pkg.download_size > 0 {
            pkg_format_size(pkg.download_size)
        } else {
            String::new()
        });
        row_parts.check.set_visible(!held);
        // Compute first: set_active fires the toggled handler, which borrows
        // the exclusion set mutably.
        let included = !self.inner.excluded.borrow().contains(&pkg.name);
        row_parts.check.set_active(included);
        row_parts
            .check
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Include {} in the upgrade",
                pkg.name
            ))]);
        row_parts.held.set_visible(held);
        row_parts.upgrade.set_visible(!held);
        row_parts
            .upgrade
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "Upgrade only {}",
                pkg.name
            ))]);
        if held {
            row.add_css_class("update-held");
        } else {
            row.remove_css_class("update-held");
        }
        self.set_icon(&row_parts.icon, &pkg.name);
    }

    fn set_icon(&self, image: &gtk::Image, package: &str) {
        let mut icons = self.inner.icons.borrow_mut();
        let (gicon, name) = icons.entry(package.to_string()).or_insert_with(|| {
            let source = crate::ui::workflows::application_icon(package);
            (source.gicon(), source.icon_name())
        });
        if let Some(gicon) = gicon {
            image.set_from_gicon(gicon);
        } else if let Some(name) = name {
            image.set_icon_name(Some(name));
        }
    }
}
