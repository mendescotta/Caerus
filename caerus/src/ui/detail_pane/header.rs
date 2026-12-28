// SPDX-License-Identifier: GPL-3.0-or-later
//! The top of the details pane: icon, name, version, state and description.
use super::cards::clear;
use crate::backend::package::{Package, PkgState};
use gtk::prelude::*;

pub(super) struct Header {
    pub(super) root: gtk::Box,
    icon: gtk::Image,
    name: gtk::Label,
    version: gtk::Label,
    state: gtk::Label,
    update: gtk::Label,
    tags: gtk::Box,
    description: gtk::Label,
}

impl Header {
    pub(super) fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let icon = gtk::Image::from_icon_name("package-x-generic-symbolic");
        icon.set_pixel_size(24);
        icon.set_halign(gtk::Align::Start);
        icon.set_valign(gtk::Align::Start);
        root.append(&icon);

        let name = text_label("title-3", gtk::pango::WrapMode::WordChar);
        name.set_max_width_chars(30);
        let version = text_label("dim-label", gtk::pango::WrapMode::WordChar);
        version.set_max_width_chars(30);
        let state = chip("", None);
        let update = chip("", None);
        update.set_wrap(true);
        update.set_visible(false);
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for chip in [&state, &update] {
            chip.set_halign(gtk::Align::Start);
            chips.append(chip);
        }
        let tags = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        tags.set_margin_top(2);
        let description = text_label("dim-label", gtk::pango::WrapMode::Word);
        description.set_margin_top(4);
        description.set_hexpand(true);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
        column.set_hexpand(true);
        column.append(&name);
        column.append(&version);
        column.append(&chips);
        column.append(&tags);
        column.append(&description);
        root.append(&column);
        Self {
            root,
            icon,
            name,
            version,
            state,
            update,
            tags,
            description,
        }
    }

    pub(super) fn show(&self, pkg: &Package) {
        self.name.set_text(&pkg.name);
        let version = version_text(pkg);
        self.version.set_visible(version.is_some());
        self.version.set_text(version.as_deref().unwrap_or(""));

        let image = crate::ui::workflows::application_icon(&pkg.name);
        match image.gicon() {
            Some(icon) => self.icon.set_from_gicon(&icon),
            None => self.icon.set_icon_name(image.icon_name().as_deref()),
        }
        self.show_state(pkg);

        clear(&self.tags);
        let tags = pkg.tags.split([',', ' ']).map(str::trim);
        for tag in tags.filter(|tag| !tag.is_empty()) {
            self.tags.append(&chip(tag, None));
        }
        let description = description(pkg).unwrap_or("No description available.");
        self.description.set_text(description);
    }

    fn show_state(&self, pkg: &Package) {
        for class in ["chip-ok", "chip-warn", "chip-err"] {
            self.state.remove_css_class(class);
        }
        let upgradable = pkg.state == PkgState::Upgradable;
        // The second chip already tells about the upgrade.
        let (text, class) = state_text(if upgradable {
            PkgState::Installed
        } else {
            pkg.state
        });
        self.state.set_text(text);
        if let Some(class) = class {
            self.state.add_css_class(class);
        }
        if upgradable {
            let target = pkg.version_available.as_deref().unwrap_or("");
            self.update.set_text(&format!("Update to {target}"));
            self.update.add_css_class("chip-warn");
        }
        self.update.set_visible(upgradable);
    }
}

fn text_label(class: &str, wrap: gtk::pango::WrapMode) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.set_xalign(0.0);
    label.set_selectable(true);
    label.add_css_class(class);
    label.set_wrap(true);
    label.set_wrap_mode(wrap);
    label
}

pub(super) fn chip(text: &str, class: Option<&str>) -> gtk::Label {
    let chip = gtk::Label::new(Some(text));
    chip.add_css_class("chip");
    if let Some(class) = class {
        chip.add_css_class(class);
    }
    chip.set_valign(gtk::Align::Center);
    chip
}

pub(super) fn state_text(state: PkgState) -> (&'static str, Option<&'static str>) {
    match state {
        PkgState::NotInstalled => ("Not installed", None),
        PkgState::Installed => ("Installed", Some("chip-ok")),
        PkgState::Upgradable => ("Upgrade available", Some("chip-warn")),
        PkgState::OnHold => ("On hold", Some("chip-warn")),
        PkgState::Broken => ("Broken", Some("chip-err")),
    }
}

/// The long description, else the short one.
pub(super) fn description(pkg: &Package) -> Option<&str> {
    let texts = [pkg.long_desc.as_deref(), Some(pkg.short_desc.as_str())];
    texts.into_iter().flatten().find(|text| !text.is_empty())
}

fn version_text(pkg: &Package) -> Option<String> {
    match (&pkg.version_installed, &pkg.version_available) {
        (Some(installed), Some(available)) if pkg.candidate_stale => {
            Some(format!("{installed} · Cached candidate {available}"))
        }
        (None, Some(available)) if pkg.candidate_stale => {
            Some(format!("{available} · Cached candidate"))
        }
        (Some(installed), Some(available)) if pkg.has_newer_available_version() => {
            Some(format!("{installed}  \u{2192}  {available}"))
        }
        (Some(version), _) | (None, Some(version)) => Some(version.clone()),
        (None, None) => None,
    }
}
