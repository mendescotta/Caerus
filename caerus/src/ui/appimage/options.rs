// SPDX-License-Identifier: GPL-3.0-or-later
//! The editor for an AppImage's extra arguments and environment variables.
use super::Actions;
use crate::backend::appimage::{set_launch_options, AppImageApp};
use crate::backend::appimage_launch::LaunchOptions;
use crate::ui::dialog_util::{cancel_button_row, modal_window, run_async_unfinished};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

fn caption(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.add_css_class("caption");
    label.add_css_class("dim-label");
    label
}

/// One environment variable row of the launch options editor.
#[derive(Clone)]
struct EnvRow {
    container: gtk::Box,
    name: gtk::Entry,
    value: gtk::Entry,
}

type EnvRows = Rc<RefCell<Vec<EnvRow>>>;

fn add_env_row(list: &gtk::Box, rows: &EnvRows, name: &str, value: &str) {
    let container = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let name_entry = gtk::Entry::new();
    name_entry.set_text(name);
    name_entry.set_placeholder_text(Some("NAME"));
    name_entry.set_width_chars(16);
    name_entry.update_property(&[gtk::accessible::Property::Label("Variable name")]);
    let value_entry = gtk::Entry::new();
    value_entry.set_text(value);
    value_entry.set_placeholder_text(Some("value"));
    value_entry.set_hexpand(true);
    value_entry.update_property(&[gtk::accessible::Property::Label("Variable value")]);
    let remove = gtk::Button::from_icon_name("list-remove-symbolic");
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove variable"));
    remove.update_property(&[gtk::accessible::Property::Label("Remove variable")]);
    container.append(&name_entry);
    container.append(&gtk::Label::new(Some("=")));
    container.append(&value_entry);
    container.append(&remove);
    list.append(&container);
    rows.borrow_mut().push(EnvRow {
        container: container.clone(),
        name: name_entry,
        value: value_entry,
    });
    let list = list.downgrade();
    let rows = Rc::downgrade(rows);
    // The container owns this button: a strong reference here would be a cycle.
    let container = container.downgrade();
    remove.connect_clicked(move |_| {
        if let (Some(list), Some(rows), Some(container)) =
            (list.upgrade(), rows.upgrade(), container.upgrade())
        {
            list.remove(&container);
            rows.borrow_mut().retain(|row| row.container != container);
        }
    });
}

/// The options as typed: blank rows are skipped, nothing else is judged
/// here (`LaunchOptions::validated` does that).
fn typed_options(args: &gtk::Entry, rows: &EnvRows) -> LaunchOptions {
    LaunchOptions {
        args: args.text().to_string(),
        env: rows
            .borrow()
            .iter()
            .map(|row| {
                (
                    row.name.text().trim().to_string(),
                    row.value.text().to_string(),
                )
            })
            .filter(|(name, value)| !(name.is_empty() && value.is_empty()))
            .collect(),
    }
}

/// Editor for an app's extra arguments and environment variables. Save
/// rewrites the desktop entry; a failure is shown inside the dialog.
pub(super) fn show(parent: Option<&gtk::Window>, actions: &Rc<Actions>, app: &AppImageApp) {
    let (dlg, outer) = modal_window("Launch options", parent, false, (520, -1), 10);

    let heading = gtk::Label::new(Some(&format!("Launch options for {}", app.name)));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    heading.add_css_class("heading");
    outer.append(&heading);

    outer.append(&caption(
        "Arguments (quotes group words; nothing is expanded)",
    ));
    let args = gtk::Entry::new();
    args.set_text(&app.launch.args);
    args.set_placeholder_text(Some("--ozone-platform=wayland"));
    args.set_activates_default(false);
    args.update_property(&[gtk::accessible::Property::Label("Arguments")]);
    outer.append(&args);

    outer.append(&caption("Environment variables"));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);
    let rows: EnvRows = Rc::default();
    for (name, value) in &app.launch.env {
        add_env_row(&list, &rows, name, value);
    }
    // Bounded, so many rows cannot push Add Variable and Save off screen.
    let rows_scroll = gtk::ScrolledWindow::new();
    rows_scroll.set_child(Some(&list));
    rows_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    rows_scroll.set_propagate_natural_height(true);
    rows_scroll.set_max_content_height(240);
    outer.append(&rows_scroll);
    let add = gtk::Button::with_label("Add Variable");
    add.add_css_class("flat");
    add.set_halign(gtk::Align::Start);
    {
        let list = list.clone();
        let rows = rows.clone();
        add.connect_clicked(move |_| add_env_row(&list, &rows, "", ""));
    }
    outer.append(&add);

    let error = gtk::Label::new(None);
    error.set_xalign(0.0);
    error.set_wrap(true);
    error.set_selectable(true);
    error.add_css_class("error");
    error.set_visible(false);
    outer.append(&error);

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    btn_box.append(&save);
    outer.append(&btn_box);

    // Weak: the window owns these buttons, so a strong capture would keep
    // the closed editor's widget tree alive.
    let dlg_for_cancel = dlg.downgrade();
    cancel_btn.connect_clicked(move |_| {
        if let Some(dlg) = dlg_for_cancel.upgrade() {
            dlg.close();
        }
    });

    let actions = Rc::downgrade(actions);
    let app = app.clone();
    let dlg_for_save = dlg.downgrade();
    save.connect_clicked(move |button| {
        let options = match typed_options(&args, &rows).validated() {
            Ok(options) => options,
            Err(message) => {
                error.set_text(&message);
                error.set_visible(true);
                return;
            }
        };
        error.set_visible(false);
        button.set_sensitive(false);
        let id = app.desktop_path.clone();
        let app = app.clone();
        let button = button.clone();
        let error = error.clone();
        let dlg = dlg_for_save.upgrade();
        let actions = actions.clone();
        run_async_unfinished(
            move || set_launch_options(&app, &options),
            move |result| {
                button.set_sensitive(true);
                match result.and_then(|r| r) {
                    Ok(_) => {
                        if let Some(actions) = actions.upgrade() {
                            actions.checks.borrow_mut().forget(&id);
                            actions.say(None);
                            actions.reload();
                        }
                        if let Some(dlg) = &dlg {
                            dlg.close();
                        }
                    }
                    Err(message) => {
                        error.set_text(&message);
                        error.set_visible(true);
                    }
                }
            },
        );
    });

    dlg.present();
}
