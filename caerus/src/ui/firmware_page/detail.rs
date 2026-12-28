// SPDX-License-Identifier: GPL-3.0-or-later
//! One device: what it is, its releases and the button to update it.
use super::{wrapped_label, Inner, Tool};
use crate::backend::firmware::{install_block, FwDevice, FwRelease, InstallBlock};
use crate::ui::widgets::{link_or_text, status_pill, PillKind};
use gtk::prelude::*;
use std::rc::Rc;

impl Inner {
    pub(super) fn render_detail(self: &Rc<Self>) {
        while let Some(child) = self.detail.first_child() {
            self.detail.remove(&child);
        }
        let device = {
            let state = self.state.borrow();
            state
                .selected
                .as_ref()
                .and_then(|id| state.devices.iter().find(|d| &d.id == id))
                .cloned()
        };
        let Some(device) = device else {
            let hint = gtk::Label::new(Some("Select a device to see its firmware details."));
            hint.add_css_class("dim-label");
            hint.set_margin_top(24);
            self.detail.append(&hint);
            return;
        };
        self.show_device(&device);

        let heading = gtk::Label::new(Some("Available releases"));
        heading.set_xalign(0.0);
        heading.add_css_class("heading");
        heading.set_margin_top(8);
        self.detail.append(&heading);
        let (releases, error) = {
            let state = self.state.borrow();
            (
                state.releases.get(&device.id).cloned().unwrap_or_default(),
                state.release_errors.get(&device.id).cloned(),
            )
        };
        if let Some(error) = error {
            let label = wrapped_label(&format!("Could not check for updates: {error}"));
            label.add_css_class("error");
            self.detail.append(&label);
        } else if releases.is_empty() {
            let none = gtk::Label::new(Some("No updates available. The firmware is up to date."));
            none.set_xalign(0.0);
            none.add_css_class("dim-label");
            self.detail.append(&none);
        }
        for release in &releases {
            self.detail.append(&release_card(release));
        }
        if let Some(release) = releases.into_iter().next() {
            self.show_install(device, release);
        } else if self.state.borrow().service_stopped {
            self.detail.append(&warning(STOPPED));
        }
    }

    fn show_device(&self, device: &FwDevice) {
        let name = wrapped_label(&device.name);
        name.set_selectable(true);
        name.add_css_class("title-3");
        self.detail.append(&name);
        if !device.summary.is_empty() {
            let summary = wrapped_label(&device.summary);
            summary.set_selectable(true);
            self.detail.append(&summary);
        }
        let facts = gtk::Grid::new();
        facts.set_column_spacing(12);
        facts.set_row_spacing(4);
        let mut row = 0;
        for (label, value) in [
            ("Vendor", device.vendor.as_str()),
            ("Current version", device.version.as_str()),
        ] {
            if value.is_empty() {
                continue;
            }
            let key = gtk::Label::new(Some(label));
            key.set_xalign(0.0);
            key.add_css_class("dim-label");
            let text = gtk::Label::new(Some(value));
            text.set_xalign(0.0);
            text.set_selectable(true);
            facts.attach(&key, 0, row, 1, 1);
            facts.attach(&text, 1, row, 1, 1);
            row += 1;
        }
        self.detail.append(&facts);
        let flags = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        for label in device.flag_labels() {
            flags.append(&status_pill(label, PillKind::Neutral));
        }
        self.detail.append(&flags);

        if let Some(failure) = device.last_update_failure() {
            let label = wrapped_label(&format!("The last update failed: {failure}"));
            label.set_selectable(true);
            label.add_css_class("error");
            self.detail.append(&label);
        }
    }

    /// The button for the newest release, and why it cannot be used if so.
    fn show_install(self: &Rc<Self>, device: FwDevice, release: FwRelease) {
        let (props, busy, stopped, tool) = {
            let state = self.state.borrow();
            (
                state.props,
                state.busy,
                state.service_stopped,
                state.tool.clone(),
            )
        };
        let block = install_block(&device, props, true).or_else(|| {
            release
                .checksums
                .is_empty()
                .then_some(InstallBlock::NoChecksum)
        });
        let install = gtk::Button::with_label(&format!("Update to {}", release.version));
        install.add_css_class("suggested-action");
        install.set_halign(gtk::Align::Start);
        install.set_margin_top(8);
        let tool_ready = matches!(tool, Tool::Found(_));
        install.set_sensitive(block.is_none() && busy.is_none() && tool_ready && !stopped);
        self.detail.append(&install);
        if stopped {
            self.detail.append(&warning(STOPPED));
        } else if tool == Tool::Missing {
            self.detail.append(&warning(
                "fwupdmgr was not found. Install the fwupd package to update firmware here.",
            ));
        } else if let Some(block) = block {
            self.detail.append(&warning(&block.message()));
        }
        let weak = Rc::downgrade(self);
        install.connect_clicked(move |button| {
            if let Some(this) = weak.upgrade() {
                this.prepare_install(button, &device, &release);
            }
        });
    }
}

const STOPPED: &str = "Firmware service stopped: reconnect to update.";

fn warning(text: &str) -> gtk::Label {
    let label = wrapped_label(text);
    label.add_css_class("warning");
    label
}

fn release_card(release: &FwRelease) -> gtk::Box {
    let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
    card.add_css_class("card");
    card.set_margin_top(4);
    let title = gtk::Label::new(Some(&format!("Version {}", release.version)));
    title.set_xalign(0.0);
    title.set_selectable(true);
    title.add_css_class("heading");
    card.append(&title);
    if !release.summary.is_empty() {
        let summary = gtk::Label::new(Some(&release.summary));
        summary.set_xalign(0.0);
        summary.set_wrap(true);
        summary.set_selectable(true);
        card.append(&summary);
    }
    if !release.details_url.is_empty() {
        let link = link_or_text(&release.details_url, "Read more");
        link.set_halign(gtk::Align::Start);
        card.append(&link);
    }
    card
}
