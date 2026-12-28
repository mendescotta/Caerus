// SPDX-License-Identifier: GPL-3.0-or-later
//! The widgets of the page, before anything is connected.
use super::{icon_name, wrapped_label, Inner, State};
use crate::ui::widgets::{EmptyState, PageHeader};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};

/// The page and its two buttons that connect to fwupd again.
pub(super) struct Built {
    pub(super) inner: Inner,
    pub(super) retry: gtk::Button,
    pub(super) reconnect: gtk::Button,
}

pub(super) fn build() -> Built {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let header = PageHeader::new(
        "Firmware",
        "Updates for devices supported by fwupd and the Linux Vendor Firmware Service",
    );
    let refresh_button = gtk::Button::with_label("Refresh metadata");
    refresh_button.set_tooltip_text(Some("Download the latest firmware metadata"));
    let spinner = gtk::Spinner::new();
    let lvfs = gtk::LinkButton::with_label("https://fwupd.org/", "About LVFS");
    let top = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    header.widget().set_hexpand(true);
    top.append(header.widget());
    top.append(&spinner);
    top.append(&lvfs);
    top.append(&refresh_button);
    root.append(&top);

    let battery_banner = wrapped_label("");
    battery_banner.add_css_class("warning");
    battery_banner.set_visible(false);
    root.append(&battery_banner);
    let service_label = gtk::Label::new(Some("Firmware service stopped"));
    service_label.set_xalign(0.0);
    service_label.add_css_class("warning");
    let (service_banner, reconnect) = banner(&service_label, "Reconnect");
    root.append(&service_banner);
    let metadata_label = wrapped_label("");
    let (metadata_banner, banner_refresh) = banner(&metadata_label, "Refresh");
    root.append(&metadata_banner);

    let list = gtk::ListBox::new();
    let detail = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let error = EmptyState::new(icon_name(), "Firmware service unavailable", "");
    let retry = gtk::Button::with_label("Try again");
    error.add_action(&retry);
    let stack = page_stack(&error, &content(&list, &detail));
    root.append(&stack);

    let status = wrapped_label("");
    status.set_selectable(true);
    status.set_visible(false);
    root.append(&status);
    let log_view = gtk::TextView::new();
    log_view.set_editable(false);
    log_view.set_cursor_visible(false);
    log_view.set_monospace(true);
    log_view.set_wrap_mode(gtk::WrapMode::WordChar);
    let log_scroll = gtk::ScrolledWindow::new();
    log_scroll.set_min_content_height(140);
    log_scroll.set_child(Some(&log_view));
    let log_expander = gtk::Expander::new(Some("fwupdmgr output"));
    log_expander.set_child(Some(&log_scroll));
    log_expander.set_visible(false);
    root.append(&log_expander);

    let inner = Inner {
        root,
        available: Cell::new(false),
        on_available: RefCell::new(None),
        stack,
        error,
        list,
        rebuilding: Cell::new(false),
        detail,
        battery_banner,
        service_banner,
        metadata_banner,
        metadata_label,
        refresh_button,
        banner_refresh,
        spinner,
        status,
        log_expander,
        log: log_view.buffer(),
        state: RefCell::new(State::default()),
    };
    Built {
        inner,
        retry,
        reconnect,
    }
}

/// A hidden row with a message and one button.
fn banner(label: &gtk::Label, action: &str) -> (gtk::Box, gtk::Button) {
    label.set_hexpand(true);
    let banner = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let button = gtk::Button::with_label(action);
    banner.append(label);
    banner.append(&button);
    banner.set_visible(false);
    (banner, button)
}

fn page_stack(error: &EmptyState, content: &gtk::Paned) -> gtk::Stack {
    let stack = gtk::Stack::new();
    stack.set_vexpand(true);
    let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
    loading.set_valign(gtk::Align::Center);
    let loading_spinner = gtk::Spinner::new();
    loading_spinner.start();
    loading.append(&loading_spinner);
    loading.append(&gtk::Label::new(Some("Looking for devices\u{2026}")));
    stack.add_named(&loading, Some("loading"));
    stack.add_named(error.widget(), Some("error"));
    let empty = EmptyState::new(
        icon_name(),
        "No updatable devices",
        "fwupd found no devices whose firmware can be updated.",
    );
    stack.add_named(empty.widget(), Some("empty"));

    stack.add_named(content, Some("content"));
    stack
}

/// The device list beside the details of the selected one.
fn content(list: &gtk::ListBox, detail: &gtk::Box) -> gtk::Paned {
    list.set_selection_mode(gtk::SelectionMode::Single);
    list.add_css_class("navigation-sidebar");
    let list_scroll = gtk::ScrolledWindow::new();
    list_scroll.set_child(Some(list));
    list_scroll.set_min_content_width(260);
    detail.set_margin_start(12);
    detail.set_margin_end(12);
    detail.set_margin_top(8);
    let detail_scroll = gtk::ScrolledWindow::new();
    detail_scroll.set_child(Some(detail));
    let paned = gtk::Paned::new(gtk::Orientation::Horizontal);
    paned.set_start_child(Some(&list_scroll));
    paned.set_end_child(Some(&detail_scroll));
    paned.set_position(300);
    paned.set_resize_start_child(false);
    paned.set_shrink_start_child(false);
    paned
}
