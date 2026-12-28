// SPDX-License-Identifier: GPL-3.0-or-later
//! The window that lists, adds and removes repositories.

#[cfg(feature = "apk")]
mod apk_form;
mod scan;
#[cfg(test)]
mod tests;

use crate::backend::session::Session;
use crate::ui::dialog_util::{close_button, confirm, modal_window, present_focused, Confirm, Line};
#[cfg(feature = "apk")]
use apk_form::{apk_add, ApkAddForm};
use gtk::prelude::*;
pub(crate) use scan::configured_repo_urls;
use scan::{is_apk_backend, scan_configured_repos};
#[cfg(not(feature = "apk"))]
use std::cell::RefCell;
use std::rc::Rc;

/// `(file name, fingerprint)` of a key to show in the confirmation.
type KeyShown<'a> = Option<(&'a str, &'a str)>;

fn confirm_add_repo(
    parent: Option<&gtk::Window>,
    url: &str,
    key: KeyShown<'_>,
    cb: impl FnOnce(bool) + 'static,
) {
    let details = key.map(|(filename, fingerprint)| format!("{filename}\nSHA-256: {fingerprint}"));
    let mut body = vec![
        Line::Text(
            "Caerus doesn't verify custom repositories the way the official \
             Void mirrors are verified. If this repository is unsigned or \
             untrusted, packages installed from it could compromise your \
             system — Caerus always installs with automatic confirmation, so \
             no further warning will be shown at install time.",
        ),
        Line::Detail(url),
    ];
    if let Some(details) = &details {
        body.push(Line::Text(
            "This signing key will also be trusted by APK for every package it \
             verifies. Only continue if the fingerprint matches the one \
             published by the repository's maintainer.",
        ));
        body.push(Line::Detail(details));
    }
    let ask = Confirm {
        title: "Add Repository?",
        body: &body,
        action: if key.is_some() {
            "Trust Key and Add Repository"
        } else {
            "Add Repository"
        },
        destructive: false,
    };
    confirm(parent, &ask, cb);
}

#[cfg_attr(
    all(feature = "apk", not(test)),
    expect(dead_code, reason = "only XBPS pins keys")
)]
fn fingerprint_from_log(line: &str) -> Option<String> {
    let (_, rest) = line.split_once("Fingerprint:")?;
    let fp = rest.trim().to_ascii_lowercase();
    let valid =
        fp.len() >= 8 && fp.contains(':') && fp.chars().all(|c| c.is_ascii_hexdigit() || c == ':');
    valid.then_some(fp)
}

#[cfg_attr(feature = "apk", expect(dead_code, reason = "only XBPS pins keys"))]
fn trust_key_and_sync(inner: &Rc<Inner>, entry: &gtk::Entry, url: &str, fingerprint: &str) {
    let inner2 = inner.clone();
    let entry2 = entry.clone();
    let fp = fingerprint.to_string();
    let ask = Confirm {
        title: "Trust Repository Key?",
        body: &[
            Line::Text(
                "This repository is signed with a key your system doesn't know yet. \
                 Only continue if this fingerprint matches the one published by the \
                 repository's maintainer. Caerus will import exactly this key and \
                 refuse any other.",
            ),
            Line::Detail(url),
            Line::Detail(fingerprint),
        ],
        action: "Trust Key and Sync",
        destructive: false,
    };
    confirm(Some(&inner.dlg), &ask, move |confirmed| {
        if !confirmed {
            return;
        }
        let inner3 = inner2.clone();
        let entry3 = entry2.clone();
        let commands = vec![format!("SYNC_TRUST {fp}")];
        crate::ui::apply_dialog::run_recorded(
            Some(&inner2.dlg),
            &inner2.session,
            &commands,
            "Trusting Repository Key",
            move |_success| {
                entry3.set_text("");
                refresh(&inner3);
                (inner3.on_changed)();
            },
        );
    });
}

struct Inner {
    dlg: gtk::Window,
    session: Rc<dyn Session>,
    repos_list: gtk::ListBox,
    on_changed: Box<dyn Fn()>,
}

fn refresh(inner: &Rc<Inner>) {
    if is_apk_backend() {
        // Resolving APK repositories runs `apk query` over every package:
        // keep that off the GTK thread.
        let inner = inner.clone();
        crate::ui::dialog_util::run_async(scan_configured_repos, move |repos| {
            populate(&inner, repos.unwrap_or_default());
        });
    } else {
        populate(inner, scan_configured_repos());
    }
}

fn populate(inner: &Rc<Inner>, repos: Vec<(String, bool, bool)>) {
    while let Some(child) = inner.repos_list.first_child() {
        inner.repos_list.remove(&child);
    }
    for (url, in_etc, enabled) in repos {
        let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        row_box.set_margin_start(8);
        row_box.set_margin_end(8);
        row_box.set_margin_top(4);
        row_box.set_margin_bottom(4);

        let l = gtk::Label::new(Some(&url));
        l.set_xalign(0.0);
        l.set_hexpand(true);
        l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        l.set_selectable(true);
        if !enabled {
            l.add_css_class("dim-label");
        }
        row_box.append(&l);

        if !in_etc {
            let badge = gtk::Label::new(Some("vendor"));
            badge.add_css_class("dim-label");
            badge.set_tooltip_text(Some(if is_apk_backend() {
                "System package configuration"
            } else {
                "Void default repository — can be disabled, but not removed here"
            }));
            row_box.append(&badge);
        }

        if is_apk_backend() {
            if in_etc {
                row_box.append(&remove_button(inner, &url));
            }
            inner.repos_list.append(&repo_row(row_box));
            continue;
        }
        let switch = gtk::Switch::new();
        switch.set_state(enabled);
        switch.set_active(enabled);
        switch.set_valign(gtk::Align::Center);
        switch.set_tooltip_text(Some("Enable/disable this repository"));
        {
            let inner = inner.clone();
            let url = url.clone();
            switch.connect_state_set(move |switch, want_enabled| {
                let inner2 = inner.clone();
                let switch = switch.clone();
                let verb = if want_enabled {
                    "ENABLEREPO"
                } else {
                    "DISABLEREPO"
                };
                let commands = vec![format!("{verb} {url}"), "SYNC".to_string()];
                let title = if want_enabled {
                    "Enabling Repository"
                } else {
                    "Disabling Repository"
                };
                crate::ui::apply_dialog::run_recorded(
                    Some(&inner.dlg),
                    &inner.session,
                    &commands,
                    title,
                    move |success| {
                        if success {
                            switch.set_state(want_enabled);
                        }
                        refresh(&inner2);
                        (inner2.on_changed)();
                    },
                );
                glib::Propagation::Stop
            });
        }
        row_box.append(&switch);

        if in_etc {
            row_box.append(&remove_button(inner, &url));
        }

        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_activatable(false);
        row.set_child(Some(&row_box));
        inner.repos_list.append(&row);
    }
}

fn remove_button(inner: &Rc<Inner>, url: &str) -> gtk::Button {
    let btn = gtk::Button::from_icon_name("user-trash-symbolic");
    btn.set_tooltip_text(Some("Remove this repository"));
    btn.add_css_class("flat");
    let inner = inner.clone();
    let url = url.to_owned();
    btn.connect_clicked(move |_| {
        let inner2 = inner.clone();
        let url2 = url.clone();
        let ask = Confirm {
            title: "Remove Repository?",
            body: &[
                Line::Text(
                    "This repository will no longer be used for syncing or installing \
                     packages. Packages already installed from it are not affected.",
                ),
                Line::Detail(&url),
            ],
            action: "Remove Repository",
            destructive: true,
        };
        confirm(Some(&inner.dlg), &ask, move |confirmed| {
            if !confirmed {
                return;
            }
            let inner3 = inner2.clone();
            let commands = vec![format!("REMOVEREPO {}", url2), "SYNC".to_string()];
            crate::ui::apply_dialog::run_recorded(
                Some(&inner2.dlg),
                &inner2.session,
                &commands,
                "Removing Repository",
                move |_success| {
                    refresh(&inner3);
                    (inner3.on_changed)();
                },
            );
        });
    });
    btn
}

fn repo_row(row_box: gtk::Box) -> gtk::ListBoxRow {
    let row = gtk::ListBoxRow::new();
    row.set_selectable(false);
    row.set_activatable(false);
    row.set_child(Some(&row_box));
    row
}

pub(crate) fn show(
    parent: Option<&gtk::Window>,
    session: &Rc<dyn Session>,
    on_changed: impl Fn() + 'static,
) {
    let (dlg, outer) = modal_window("Repositories", parent, true, (500, 380), 8);

    let repos_scroll = gtk::ScrolledWindow::new();
    repos_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
    repos_scroll.set_vexpand(true);
    let repos_list = gtk::ListBox::new();
    repos_list.set_selection_mode(gtk::SelectionMode::None);
    repos_scroll.set_child(Some(&repos_list));
    outer.append(&repos_scroll);

    let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    add_row.set_margin_top(8);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("https://repo-default.voidlinux.org/current"));
    entry.set_hexpand(true);
    entry.set_activates_default(true);
    let add_btn = gtk::Button::with_label("Add");
    add_btn.add_css_class("suggested-action");
    add_row.append(&entry);
    add_row.append(&add_btn);
    outer.append(&add_row);
    #[cfg(feature = "apk")]
    let apk_form = ApkAddForm::new(&dlg);
    #[cfg(feature = "apk")]
    {
        add_row.insert_child_after(&apk_form.format, Some(&entry));
        outer.append(&apk_form.row);
        let note = gtk::Label::new(Some(
            "APK repositories added here are kept in a Caerus-managed list \
             (/etc/apk/repositories.d/caerus.list, apk-tools 3 / Alpine 3.23 and newer). \
             Others are shown for inspection only.",
        ));
        note.set_xalign(0.0);
        note.set_wrap(true);
        note.add_css_class("dim-label");
        outer.append(&note);
    }

    close_button(&outer, &dlg, 4);

    dlg.set_default_widget(Some(&add_btn));

    let inner = Rc::new(Inner {
        dlg: dlg.clone(),
        session: session.clone(),
        repos_list,
        on_changed: Box::new(on_changed),
    });

    #[cfg(feature = "apk")]
    {
        let inner = inner.clone();
        let entry = entry.clone();
        add_btn.connect_clicked(move |_| apk_add(&inner, &entry, &apk_form));
    }
    #[cfg(not(feature = "apk"))]
    {
        let inner = inner.clone();
        let entry = entry.clone();
        add_btn.connect_clicked(move |_| {
            let url = entry.text().trim().to_string();
            if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
                return;
            }
            let inner2 = inner.clone();
            let entry2 = entry.clone();
            let url_for_run = url.clone();
            confirm_add_repo(Some(&inner.dlg), &url, None, move |confirmed| {
                if !confirmed {
                    return;
                }
                let inner3 = inner2.clone();
                let entry3 = entry2.clone();
                let url3 = url_for_run.clone();
                let commands = vec![format!("ADDREPO {}", url_for_run), "SYNC".to_string()];
                let seen_fp: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
                let log_id = inner2.session.connect_log(Box::new({
                    let seen_fp = seen_fp.clone();
                    move |line| {
                        if let Some(fp) = fingerprint_from_log(line) {
                            *seen_fp.borrow_mut() = Some(fp);
                        }
                    }
                }));
                crate::ui::apply_dialog::run_recorded(
                    Some(&inner2.dlg),
                    &inner2.session,
                    &commands,
                    "Adding Repository",
                    move |success| {
                        inner3.session.disconnect_log(log_id);
                        let pending_key = seen_fp.borrow_mut().take();
                        if let (false, Some(fp)) = (success, pending_key) {
                            trust_key_and_sync(&inner3, &entry3, &url3, &fp);
                            return;
                        }
                        entry3.set_text("");
                        refresh(&inner3);
                        (inner3.on_changed)();
                    },
                );
            });
        });
    }

    refresh(&inner);

    present_focused(&dlg, &entry);
}
