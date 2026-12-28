// SPDX-License-Identifier: GPL-3.0-or-later
//! Taking AppImages under Caerus's management: files the user picks, and ones
//! other tools set up.
use super::{ask, Actions, Ask};
use crate::backend::appimage::{extraction_runs_the_appimage, integrate_with_consent};
use crate::backend::appimage_foreign::{adopt, ForeignAppImage};
use crate::ui::dialog_util::{run_async, run_async_unfinished};
use crate::ui::store_parts::heading;
use gtk::gio;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn runtime_warning(path: &Path) -> String {
    format!(
        "Caerus has to start {} to read its menu entry and icon. The program runs with your \
         permissions and can reach your files and the network. Only continue if you trust \
         where it came from.",
        path.display()
    )
}

impl Actions {
    /// Asks for a file and adds it. `button` stays off meanwhile.
    pub(crate) fn choose_and_add(self: &Rc<Self>, button: &gtk::Button) {
        let dialog = gtk::FileDialog::new();
        dialog.set_title("Add AppImage");
        let filter = gtk::FileFilter::new();
        // Case-insensitive: `.appimage` names are common too.
        filter.add_suffix("AppImage");
        filter.set_name(Some("AppImage files"));
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        dialog.set_filters(Some(&filters));
        let parent = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        let button = button.clone();
        dialog.open(parent.as_ref(), gio::Cancellable::NONE, move |result| {
            let path = result.ok().and_then(|file| file.path());
            if let (Some(actions), Some(path)) = (weak.upgrade(), path) {
                actions.check_before_add(&button, path);
            }
        });
    }

    fn check_before_add(self: &Rc<Self>, button: &gtk::Button, path: PathBuf) {
        button.set_sensitive(false);
        let weak = Rc::downgrade(self);
        let button = button.clone();
        run_async(
            move || (extraction_runs_the_appimage(&path), path),
            move |result| {
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                let (needs_runtime, path) = match result {
                    Ok(result) => result,
                    Err(message) => {
                        actions.say(Some((message, true)));
                        button.set_sensitive(true);
                        return;
                    }
                };
                if !needs_runtime {
                    return actions.add(&button, path, false);
                }
                // Running the extraction runtime requires explicit consent.
                let question = Ask {
                    message: "Run this AppImage to add it?",
                    detail: &runtime_warning(&path),
                    action: "Run and Add",
                };
                let parent = button.root().and_downcast::<gtk::Window>();
                ask(parent.as_ref(), &question, move |yes| {
                    if yes {
                        actions.add(&button, path, true);
                    } else {
                        button.set_sensitive(true);
                    }
                });
            },
        );
    }

    /// Reading the image and copying the file (100+ MB across filesystems,
    /// say) would freeze the window for seconds, so a worker does it.
    fn add(self: &Rc<Self>, button: &gtk::Button, path: PathBuf, allow_runtime: bool) {
        let button = button.clone();
        let weak = Rc::downgrade(self);
        run_async_unfinished(
            move || integrate_with_consent(&path, allow_runtime),
            move |result| {
                button.set_sensitive(true);
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                match result.and_then(|r| r) {
                    Ok(_) => {
                        actions.say(None);
                        actions.reload();
                    }
                    Err(e) => actions.say(Some((e, true))),
                }
            },
        );
    }

    /// Asks before taking `found` over, listing every file it changes, then
    /// asks again if the AppImage has to be run to read its launcher.
    fn adopt(self: &Rc<Self>, button: &gtk::Button, found: ForeignAppImage) {
        let plan: Vec<String> = found
            .plan()
            .iter()
            .map(|line| format!("• {line}"))
            .collect();
        let question = Ask {
            message: &format!("Manage {} with Caerus?", found.name),
            detail: &format!(
                "{}\n\nTrashed files can be restored from the trash.",
                plan.join("\n")
            ),
            action: "Manage",
        };
        let parent = button.root().and_downcast::<gtk::Window>();
        let weak = Rc::downgrade(self);
        let button = button.clone();
        let parent_ref = parent.as_ref().map(gtk::prelude::ObjectExt::downgrade);
        ask(parent.as_ref(), &question, move |yes| {
            if !yes {
                return;
            }
            button.set_sensitive(false);
            let path = found.path.clone();
            run_async(
                move || extraction_runs_the_appimage(&path),
                move |needs_runtime| {
                    let Some(actions) = weak.upgrade() else {
                        return;
                    };
                    if !needs_runtime.unwrap_or(false) {
                        return actions.run_adopt(&button, found, false);
                    }
                    let question = Ask {
                        message: "Run this AppImage to read its menu entry?",
                        detail: &runtime_warning(&found.path),
                        action: "Run and Continue",
                    };
                    // A reload may have replaced the button's row by now.
                    let parent = parent_ref.and_then(|parent| parent.upgrade());
                    ask(parent.as_ref(), &question, move |yes| {
                        if yes {
                            actions.run_adopt(&button, found, true);
                        } else {
                            button.set_sensitive(true);
                        }
                    });
                },
            );
        });
    }

    fn run_adopt(
        self: &Rc<Self>,
        button: &gtk::Button,
        found: ForeignAppImage,
        allow_runtime: bool,
    ) {
        let weak = Rc::downgrade(self);
        let button = button.clone();
        run_async_unfinished(
            move || adopt(&found, allow_runtime),
            move |result| {
                button.set_sensitive(true);
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                actions.say(match result.and_then(|r| r) {
                    Ok(adopted) if adopted.warnings.is_empty() => None,
                    Ok(adopted) => Some((
                        format!(
                            "{} is managed by Caerus now, but: {}",
                            adopted.app.name,
                            adopted.warnings.join("; ")
                        ),
                        true,
                    )),
                    Err(e) => Some((e, true)),
                });
                actions.reload();
            },
        );
    }
}

/// "Not managed by Caerus": AppImages other tools set up, hidden while there
/// are none.
pub(crate) fn foreign_section(actions: &Rc<Actions>) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 8);
    section.append(&heading("Not managed by Caerus"));
    let note = gtk::Label::new(Some(
        "AppImages set up by another tool or by hand, found in ~/Applications, \
         ~/AppImages, ~/.local/bin, ~/Downloads and your menu entries. \
         Managing one with Caerus gives it updates and launch options.",
    ));
    note.set_xalign(0.0);
    note.set_wrap(true);
    note.add_css_class("dim-label");
    section.append(&note);
    let rows = gtk::ListBox::new();
    rows.set_selection_mode(gtk::SelectionMode::None);
    rows.add_css_class("boxed-list");
    section.append(&rows);
    section.set_visible(false);
    let weak = Rc::downgrade(actions);
    let (weak_section, shown) = (section.downgrade(), std::cell::RefCell::new(Vec::new()));
    actions.connect_changed(move || {
        let (Some(actions), Some(section)) = (weak.upgrade(), weak_section.upgrade()) else {
            return;
        };
        let foreign = actions.foreign.borrow();
        if *foreign == *shown.borrow() {
            return;
        }
        while let Some(row) = rows.first_child() {
            rows.remove(&row);
        }
        for found in foreign.iter() {
            rows.append(&foreign_row(&actions, found));
        }
        section.set_visible(!foreign.is_empty());
        shown.replace(foreign.clone());
    });
    section
}

fn foreign_icon(found: &ForeignAppImage) -> gtk::Image {
    let image = match found.icon.as_deref() {
        // Loaded lazily, like the managed cards' icons: no decode or file
        // check on the GTK thread, and a missing file shows GTK's fallback.
        Some(icon) if Path::new(icon).is_absolute() => {
            gtk::Image::from_gicon(&gio::FileIcon::new(&gio::File::for_path(icon)))
        }
        Some(icon)
            if gtk::gdk::Display::default()
                .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(icon)) =>
        {
            gtk::Image::from_icon_name(icon)
        }
        _ => gtk::Image::from_icon_name("application-x-executable"),
    };
    image.set_pixel_size(40);
    image
}

fn foreign_row(actions: &Rc<Actions>, found: &ForeignAppImage) -> gtk::Widget {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_start(10);
    row.set_margin_end(10);
    row.set_margin_top(8);
    row.set_margin_bottom(8);
    row.append(&foreign_icon(found));
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let name = gtk::Label::new(Some(&found.name));
    name.set_xalign(0.0);
    name.add_css_class("heading");
    text.append(&name);
    let path = gtk::Label::new(Some(&found.path.display().to_string()));
    path.set_xalign(0.0);
    path.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    path.add_css_class("dim-label");
    path.add_css_class("caption");
    path.set_tooltip_text(Some(&found.path.display().to_string()));
    text.append(&path);
    row.append(&text);
    let manage = gtk::Button::with_label("Manage with Caerus");
    manage.set_valign(gtk::Align::Center);
    let weak = Rc::downgrade(actions);
    let found = found.clone();
    manage.connect_clicked(move |button| {
        if let Some(actions) = weak.upgrade() {
            actions.adopt(button, found.clone());
        }
    });
    row.append(&manage);
    row.upcast()
}
