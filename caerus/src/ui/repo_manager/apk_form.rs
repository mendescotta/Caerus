// SPDX-License-Identifier: GPL-3.0-or-later
//! Adding an APK repository with its format and key.
use super::{confirm_add_repo, refresh, Inner};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// The signing key picked for the repository being added (APK builds).
type PickedKeyCell = Rc<RefCell<Option<crate::backend::apk_key::PickedKey>>>;

/// The APK-only parts of the add form: index format and optional signing key.
#[derive(Clone)]
pub(super) struct ApkAddForm {
    pub(super) format: gtk::DropDown,
    picked: PickedKeyCell,
    status: gtk::Label,
    clear: gtk::Button,
    pub(super) row: gtk::Box,
    /// Bumped by every pick and every reset, so a read that finishes after
    /// either is discarded.
    read_seq: Rc<std::cell::Cell<u32>>,
    /// True while a picked key is still being read; Add waits for it so the
    /// repository is never added without the key the user just chose.
    reading: Rc<std::cell::Cell<bool>>,
}

impl ApkAddForm {
    pub(super) fn new(dlg: &gtk::Window) -> Self {
        use crate::backend::apk_key::read_key;
        let format = gtk::DropDown::from_strings(&["APKINDEX (v2, default)", "Packages.adb (v3)"]);
        format.set_tooltip_text(Some(
            "Which index the repository publishes: APKINDEX.tar.gz (v2) or Packages.adb (v3)",
        ));
        let picked: PickedKeyCell = Rc::new(RefCell::new(None));
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let title = gtk::Label::new(Some("Signing key (optional)"));
        let status = gtk::Label::new(Some("None"));
        status.set_xalign(0.0);
        status.set_hexpand(true);
        status.set_wrap(true);
        status.set_selectable(true);
        status.add_css_class("dim-label");
        let choose = gtk::Button::with_label("Choose\u{2026}");
        let clear = gtk::Button::with_label("Clear");
        clear.set_sensitive(false);
        row.append(&title);
        row.append(&status);
        row.append(&choose);
        row.append(&clear);
        let form = Self {
            format,
            picked,
            status,
            clear,
            row,
            read_seq: Rc::default(),
            reading: Rc::default(),
        };
        {
            let form = form.clone();
            form.clear
                .clone()
                .connect_clicked(move |_| form.reset_key());
        }
        {
            let form = form.clone();
            let dlg = dlg.clone();
            choose.connect_clicked(move |_| {
                let dialog = gtk::FileDialog::new();
                dialog.set_title("Repository signing key");
                let filter = gtk::FileFilter::new();
                for suffix in ["pub", "pem"] {
                    filter.add_suffix(suffix);
                }
                filter.set_name(Some("Public keys (.rsa.pub, .pub, .pem)"));
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));
                let form = form.clone();
                dialog.open(Some(&dlg), gio::Cancellable::NONE, move |result| {
                    let Ok(file) = result else { return };
                    let Some(path) = file.path() else { return };
                    // The file is read as the user (only its content reaches
                    // the helper), on a worker so a stalled mount cannot
                    // freeze the window. Only the latest pick may land.
                    let seq = form.read_seq.get().wrapping_add(1);
                    form.read_seq.set(seq);
                    form.picked.borrow_mut().take();
                    form.reading.set(true);
                    // Clearing stays possible: it abandons the pending read.
                    form.clear.set_sensitive(true);
                    form.status.set_text("Reading key\u{2026}");
                    form.status.remove_css_class("error");
                    form.status.add_css_class("dim-label");
                    let form = form.clone();
                    crate::ui::dialog_util::run_async(
                        move || read_key(&path),
                        move |result| {
                            if form.read_seq.get() != seq {
                                return;
                            }
                            form.reading.set(false);
                            match result {
                                Ok(Ok(key)) => form.show_key(key),
                                Ok(Err(e)) | Err(e) => form.show_key_error(&e),
                            }
                        },
                    );
                });
            });
        }
        form
    }

    fn show_key(&self, key: crate::backend::apk_key::PickedKey) {
        self.status
            .set_text(&format!("{}\nSHA-256: {}", key.key.name(), key.fingerprint));
        self.status.remove_css_class("error");
        self.status.add_css_class("dim-label");
        *self.picked.borrow_mut() = Some(key);
        self.clear.set_sensitive(true);
    }

    fn show_key_error(&self, message: &str) {
        self.picked.borrow_mut().take();
        self.clear.set_sensitive(false);
        self.status.set_text(message);
        self.status.remove_css_class("dim-label");
        self.status.add_css_class("error");
    }

    /// Forgets the key: the stored selection, the label and the button together.
    fn reset_key(&self) {
        self.read_seq.set(self.read_seq.get().wrapping_add(1));
        self.reading.set(false);
        self.picked.borrow_mut().take();
        self.status.set_text("None");
        self.status.remove_css_class("error");
        self.status.add_css_class("dim-label");
        self.clear.set_sensitive(false);
    }

    fn selected_format(&self) -> caerus_core::apk::repository::Format {
        use caerus_core::apk::repository::Format;
        if self.format.selected() == 1 {
            Format::V3
        } else {
            Format::V2
        }
    }
}

/// Adds the repository (and key) as one helper operation, then syncs. A
/// failed sync is reported separately: the repository and key stay.
pub(super) fn apk_add(inner: &Rc<Inner>, entry: &gtk::Entry, form: &ApkAddForm) {
    use caerus_core::apk::{self, repository::Repository};
    let url = entry.text().trim().to_string();
    if url.is_empty() {
        return;
    }
    let repository = match Repository::new(form.selected_format(), &url) {
        Ok(repository) => repository,
        Err(reason) => {
            gtk::AlertDialog::builder()
                .message("Invalid repository URL")
                .detail(reason.to_string())
                .build()
                .show(Some(&inner.dlg));
            return;
        }
    };
    if form.reading.get() {
        gtk::AlertDialog::builder()
            .message("Signing key still loading")
            .detail("Wait for the key to finish loading, or clear it, then add the repository.")
            .build()
            .show(Some(&inner.dlg));
        return;
    }
    let key = form.picked.borrow().clone();
    let shown = repository.line();
    let command = apk::add_command(repository, key.as_ref().map(|picked| &picked.key));
    let confirm_key = key.as_ref().map(|k| (k.key.name(), k.fingerprint.as_str()));
    let (inner, entry, form) = (inner.clone(), entry.clone(), form.clone());
    let parent = inner.dlg.clone();
    confirm_add_repo(Some(&parent), &shown, confirm_key, {
        move |confirmed| {
            if !confirmed {
                return;
            }
            let commands = vec![command.clone()];
            let (inner, entry, form) = (inner.clone(), entry.clone(), form.clone());
            crate::ui::apply_dialog::run_recorded_until_closed(
                Some(&inner.dlg.clone()),
                &inner.session.clone(),
                &commands,
                "Adding Repository",
                String::new(),
                move |success| {
                    refresh(&inner);
                    if !success {
                        return;
                    }
                    form.reset_key();
                    entry.set_text("");
                    (inner.on_changed)();
                    let inner = inner.clone();
                    crate::ui::apply_dialog::run_recorded(
                        Some(&inner.dlg.clone()),
                        &inner.session.clone(),
                        &["SYNC".to_string()],
                        "Updating Repositories",
                        move |synced| {
                            refresh(&inner);
                            (inner.on_changed)();
                            if !synced {
                                gtk::AlertDialog::builder()
                                    .message("The repository was added, but updating failed")
                                    .detail(
                                        "The repository (and its signing key, if any) stay \
                                         configured. See the log, then use Sync or remove it.",
                                    )
                                    .build()
                                    .show(Some(&inner.dlg));
                            }
                        },
                    );
                },
            );
        }
    });
}
