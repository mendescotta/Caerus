// SPDX-License-Identifier: GPL-3.0-or-later
//! The list of devices, the banners and which controls can be used.
use super::{Busy, Inner, Tool};
use crate::backend::firmware::{battery_too_low, refresh_plan, FwDevice, MetadataAge, RefreshPlan};
use crate::ui::widgets::{status_pill, PillKind};
use gtk::prelude::*;
use std::rc::Rc;

impl Inner {
    pub(super) fn rebuild_list(self: &Rc<Self>) {
        self.rebuilding.set(true);
        while let Some(row) = self.list.first_child() {
            self.list.remove(&row);
        }
        let (devices, releases, selected) = {
            let state = self.state.borrow();
            (
                state.devices.clone(),
                state.releases.clone(),
                state.selected.clone(),
            )
        };
        let mut select = None;
        for device in &devices {
            let has_update = releases.get(&device.id).is_some_and(|r| !r.is_empty());
            let row = device_row(device, has_update);
            self.list.append(&row);
            if selected.as_deref() == Some(device.id.as_str()) {
                select = Some(row);
            }
        }
        {
            let mut state = self.state.borrow_mut();
            state.row_ids = devices.iter().map(|d| d.id.clone()).collect();
            if select.is_none() {
                state.selected = None;
            }
        }
        if let Some(row) = &select {
            self.list.select_row(Some(row));
        }
        self.rebuilding.set(false);
        if devices.is_empty() {
            self.stack.set_visible_child_name("empty");
        } else {
            self.stack.set_visible_child_name("content");
        }
        self.render_detail();
    }

    pub(super) fn update_banners(&self) {
        let (props, age) = {
            let state = self.state.borrow();
            (state.props, state.age.clone())
        };
        if battery_too_low(props) {
            self.battery_banner
                .set_text("Battery too low: connect AC power before updating firmware.");
            self.battery_banner.set_visible(true);
        } else {
            self.battery_banner.set_visible(false);
        }
        match age.as_ref().and_then(MetadataAge::banner) {
            Some(text) => {
                self.metadata_label.set_text(&text);
                self.metadata_banner.set_visible(true);
            }
            None => self.metadata_banner.set_visible(false),
        }
    }

    pub(super) fn update_busy_ui(&self) {
        let (busy, loading) = {
            let state = self.state.borrow();
            (
                state.busy,
                self.stack.visible_child_name().as_deref() == Some("loading"),
            )
        };
        let tool = matches!(self.state.borrow().tool, Tool::Found(_));
        let idle = busy.is_none() && tool && !self.state.borrow().service_stopped;
        let plan = {
            let state = self.state.borrow();
            refresh_plan(state.age.as_ref(), state.refresh_cooldown)
        };
        let can_refresh = idle && matches!(plan, RefreshPlan::Run { .. });
        let tooltip = match plan {
            RefreshPlan::Disabled(reason) => reason,
            RefreshPlan::Run { .. } => "Download the latest firmware metadata",
        };
        for button in [&self.refresh_button, &self.banner_refresh] {
            button.set_sensitive(can_refresh);
            button.set_tooltip_text(Some(tooltip));
        }
        self.list.set_sensitive(busy != Some(Busy::Install));
        if busy.is_some() || loading {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    pub(super) fn set_status(&self, text: &str, error: bool) {
        self.status.set_text(text);
        self.status.set_visible(!text.is_empty());
        if error {
            self.status.add_css_class("error");
        } else {
            self.status.remove_css_class("error");
        }
    }
}

fn device_row(device: &FwDevice, has_update: bool) -> gtk::ListBoxRow {
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);
    content.set_margin_top(6);
    content.set_margin_bottom(6);
    content.set_margin_start(8);
    content.set_margin_end(8);
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let name = gtk::Label::new(Some(&device.name));
    name.set_xalign(0.0);
    name.set_hexpand(true);
    name.set_ellipsize(gtk::pango::EllipsizeMode::End);
    name.add_css_class("heading");
    top.append(&name);
    if has_update {
        top.append(&status_pill("Update available", PillKind::Accent));
    }
    content.append(&top);
    let detail = [device.vendor.as_str(), device.version.as_str()]
        .iter()
        .filter(|s| !s.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    if !detail.is_empty() {
        let sub = gtk::Label::new(Some(&detail));
        sub.set_xalign(0.0);
        sub.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sub.add_css_class("dim-label");
        sub.add_css_class("caption");
        content.append(&sub);
    }
    let row = gtk::ListBoxRow::new();
    row.set_child(Some(&content));
    row
}
