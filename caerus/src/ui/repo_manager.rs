use crate::backend::session::Session;
use crate::ui::dialog_util::{cancel_button_row, close_button, modal_window, present_focused};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// The signing key picked for the repository being added (APK builds).
#[cfg(feature = "apk")]
type PickedKey = Rc<RefCell<Option<crate::backend::apk_key::ApkKey>>>;

/// `(file name, fingerprint)` of a key to show in the confirmation.
type KeyShown<'a> = Option<(&'a str, &'a str)>;

fn confirm_add_repo(
    parent: Option<&gtk::Window>,
    url: &str,
    key: KeyShown<'_>,
    cb: impl Fn(bool) + 'static,
) {
    let cb: Rc<dyn Fn(bool)> = Rc::new(cb);
    let (dlg, outer) = modal_window("Add Repository?", parent, false, (420, -1), 10);

    let heading = gtk::Label::new(Some(
        "Caerus doesn't verify custom repositories the way the official \
         Void mirrors are verified. If this repository is unsigned or \
         untrusted, packages installed from it could compromise your \
         system — Caerus always installs with automatic confirmation, so \
         no further warning will be shown at install time.",
    ));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let url_label = gtk::Label::new(Some(url));
    url_label.set_xalign(0.0);
    url_label.set_wrap(true);
    url_label.set_selectable(true);
    url_label.add_css_class("dim-label");
    outer.append(&url_label);

    if let Some((filename, fingerprint)) = key {
        let note = gtk::Label::new(Some(
            "This signing key will also be trusted by APK for every package it \
             verifies. Only continue if the fingerprint matches the one \
             published by the repository's maintainer.",
        ));
        note.set_xalign(0.0);
        note.set_wrap(true);
        outer.append(&note);
        let details = gtk::Label::new(Some(&format!("{filename}\nSHA-256: {fingerprint}")));
        details.set_xalign(0.0);
        details.set_wrap(true);
        details.set_selectable(true);
        details.add_css_class("dim-label");
        outer.append(&details);
    }

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let add_btn = gtk::Button::with_label(if key.is_some() {
        "Trust Key and Add Repository"
    } else {
        "Add Repository"
    });
    add_btn.add_css_class("suggested-action");
    btn_box.append(&add_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            cb(false);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        add_btn.connect_clicked(move |_| {
            cb(true);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        dlg.connect_close_request(move |_| {
            cb(false);
            glib::Propagation::Proceed
        });
    }

    present_focused(&dlg, &cancel_btn);
}

#[cfg_attr(feature = "apk", allow(dead_code))] // XBPS-only key pinning
fn fingerprint_from_log(line: &str) -> Option<String> {
    let (_, rest) = line.split_once("Fingerprint:")?;
    let fp = rest.trim().to_ascii_lowercase();
    let valid =
        fp.len() >= 8 && fp.contains(':') && fp.chars().all(|c| c.is_ascii_hexdigit() || c == ':');
    valid.then_some(fp)
}

#[cfg_attr(feature = "apk", allow(dead_code))]
fn trust_key_and_sync(inner: &Rc<Inner>, entry: &gtk::Entry, url: &str, fingerprint: &str) {
    let inner2 = inner.clone();
    let entry2 = entry.clone();
    let fp = fingerprint.to_string();
    confirm_trust_key(Some(&inner.dlg), url, fingerprint, move |confirmed| {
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

#[cfg_attr(feature = "apk", allow(dead_code))]
fn confirm_trust_key(
    parent: Option<&gtk::Window>,
    url: &str,
    fingerprint: &str,
    cb: impl Fn(bool) + 'static,
) {
    let cb: Rc<dyn Fn(bool)> = Rc::new(cb);
    let (dlg, outer) = modal_window("Trust Repository Key?", parent, false, (440, -1), 10);

    let heading = gtk::Label::new(Some(
        "This repository is signed with a key your system doesn't know yet. \
         Only continue if this fingerprint matches the one published by the \
         repository's maintainer. Caerus will import exactly this key and \
         refuse any other.",
    ));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    for text in [url, fingerprint] {
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.set_wrap(true);
        label.set_selectable(true);
        label.add_css_class("dim-label");
        outer.append(&label);
    }

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let trust_btn = gtk::Button::with_label("Trust Key and Sync");
    trust_btn.add_css_class("suggested-action");
    btn_box.append(&trust_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            cb(false);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        trust_btn.connect_clicked(move |_| {
            cb(true);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        dlg.connect_close_request(move |_| {
            cb(false);
            glib::Propagation::Proceed
        });
    }

    present_focused(&dlg, &cancel_btn);
}

fn confirm_remove_repo(parent: Option<&gtk::Window>, url: &str, cb: impl Fn(bool) + 'static) {
    let cb: Rc<dyn Fn(bool)> = Rc::new(cb);
    let (dlg, outer) = modal_window("Remove Repository?", parent, false, (420, -1), 10);

    let heading = gtk::Label::new(Some(
        "This repository will no longer be used for syncing or installing \
         packages. Packages already installed from it are not affected.",
    ));
    heading.set_xalign(0.0);
    heading.set_wrap(true);
    outer.append(&heading);

    let url_label = gtk::Label::new(Some(url));
    url_label.set_xalign(0.0);
    url_label.set_wrap(true);
    url_label.set_selectable(true);
    url_label.add_css_class("dim-label");
    outer.append(&url_label);

    let (btn_box, cancel_btn) = cancel_button_row(4);
    let remove_btn = gtk::Button::with_label("Remove Repository");
    remove_btn.add_css_class("destructive-action");
    btn_box.append(&remove_btn);
    outer.append(&btn_box);

    dlg.set_default_widget(Some(&cancel_btn));

    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        cancel_btn.connect_clicked(move |_| {
            cb(false);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        let dlg = dlg.clone();
        remove_btn.connect_clicked(move |_| {
            cb(true);
            dlg.destroy();
        });
    }
    {
        let cb = cb.clone();
        dlg.connect_close_request(move |_| {
            cb(false);
            glib::Propagation::Proceed
        });
    }

    present_focused(&dlg, &cancel_btn);
}

pub(crate) fn configured_repo_urls() -> std::collections::HashSet<String> {
    // APK: the identifiers apk itself resolved stay in the set (package
    // origins use them), together with the Caerus-owned base URLs.
    #[cfg(feature = "apk")]
    if let Some(resolved) = resolved_apk_repositories() {
        use crate::backend::apk_repo_line::parse_line;
        let mut urls: std::collections::HashSet<String> = resolved.into_iter().collect();
        urls.extend(
            apk_owned_repos()
                .iter()
                .filter_map(|l| parse_line(l))
                .map(|(_, url)| url),
        );
        return urls;
    }
    scan_configured_repos()
        .into_iter()
        .map(|(url, _, _)| url)
        .collect()
}

fn scan_configured_repos() -> Vec<(String, bool, bool)> {
    if is_apk_backend() {
        #[cfg(feature = "apk")]
        if let Some(repositories) = resolved_apk_repositories() {
            return merge_apk_repos(repositories, &apk_owned_repos(), &apk_system_repo_lines());
        }
        let mut repos = std::collections::BTreeMap::new();
        for (path, _) in apk_repository_files() {
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            let ours = path.as_path() == apk_owned_file();
            for line in contents.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') || line.contains('$') {
                    continue;
                }
                repos.entry(line.to_owned()).or_insert((ours, true));
            }
        }
        return repos
            .into_iter()
            .map(|(url, (editable, enabled))| (url, editable, enabled))
            .collect();
    }
    scan_configured_repos_in("/etc/xbps.d", "/usr/share/xbps.d")
}

fn apk_owned_file() -> &'static std::path::Path {
    std::path::Path::new("/etc/apk/repositories.d/caerus.list")
}

/// Repository lines of the Caerus-owned list (the only ones Caerus edits).
#[cfg_attr(not(feature = "apk"), allow(dead_code))]
fn apk_owned_lines(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[cfg_attr(not(feature = "apk"), allow(dead_code))]
fn apk_owned_repos() -> Vec<String> {
    std::fs::read_to_string(apk_owned_file())
        .map(|text| apk_owned_lines(&text))
        .unwrap_or_default()
}

/// Resolved APK repositories (read-only, from the system) plus the
/// Caerus-owned lines (removable). `apk query --fields repositories` prints
/// each v2/v3 repository's BASE URL (database.c `url_printable`, v3.0.0), so
/// a resolved entry is hidden only on an unambiguous match: exactly one owned
/// entry has that base URL and no other configured file names it (the same
/// base could also be a v2 source of the system next to our v3 one). Whole
/// URLs are compared after trimming trailing slashes, never a prefix.
#[cfg(feature = "apk")]
fn merge_apk_repos(
    resolved: impl IntoIterator<Item = String>,
    owned: &[String],
    system: &[String],
) -> Vec<(String, bool, bool)> {
    use crate::backend::apk_repo_line::{line, parse_line, same_base};
    let owned: Vec<_> = owned.iter().filter_map(|l| parse_line(l)).collect();
    let system: Vec<_> = system.iter().filter_map(|l| parse_line(l)).collect();
    let mut rows: Vec<(String, bool, bool)> = resolved
        .into_iter()
        .filter(|base| {
            let ours = owned.iter().filter(|(_, url)| same_base(base, url)).count();
            let others = system
                .iter()
                .filter(|(_, url)| same_base(base, url))
                .count();
            !(ours == 1 && others == 0)
        })
        .map(|url| (url, false, true))
        .collect();
    rows.extend(
        owned
            .iter()
            .map(|(format, url)| (line(*format, url), true, true)),
    );
    rows.sort();
    rows.dedup_by(|a, b| a.0 == b.0);
    rows
}

/// Repository lines of every configured file except the Caerus-owned one.
#[cfg(feature = "apk")]
fn apk_system_repo_lines() -> Vec<String> {
    apk_repository_files()
        .into_iter()
        .filter(|(path, _)| path.as_path() != apk_owned_file())
        .filter_map(|(path, _)| std::fs::read_to_string(path).ok())
        .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

fn scan_configured_repos_in(etc_dir: &str, vendor_dir: &str) -> Vec<(String, bool, bool)> {
    let mut map: std::collections::BTreeMap<String, (bool, bool, bool)> =
        std::collections::BTreeMap::new();
    let mut etc_names: std::collections::HashSet<std::ffi::OsString> =
        std::collections::HashSet::new();
    for (dir, is_etc) in [(etc_dir, true), (vendor_dir, false)] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "conf")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.'))
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some(name) = path.file_name() {
                if is_etc {
                    etc_names.insert(name.to_os_string());
                } else if etc_names.contains(name) {
                    continue;
                }
            }
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in contents.lines() {
                let line = line.trim();
                let repository = line
                    .strip_prefix("repository=")
                    .map(|url| (url, true))
                    .or_else(|| {
                        is_etc
                            .then(|| line.strip_prefix("#repository="))
                            .flatten()
                            .map(|url| (url, false))
                    });
                if let Some((url, enabled)) = repository {
                    let url = url.trim();
                    if !url.is_empty() {
                        let state = map.entry(url.to_string()).or_insert((false, false, false));
                        state.0 |= is_etc;
                        state.1 |= !is_etc;
                        state.2 |= enabled;
                    }
                }
            }
        }
    }
    map.into_iter()
        .map(|(url, (has_etc, has_effective_vendor, enabled))| {
            (url, has_etc && !has_effective_vendor, enabled)
        })
        .collect()
}

#[cfg(feature = "apk")]
fn resolved_apk_repositories() -> Option<std::collections::BTreeSet<String>> {
    let output = std::process::Command::new("apk")
        .args([
            "query",
            "--from",
            "repositories",
            "--fields",
            "repositories",
            "--format",
            "json",
            "*",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let packages: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut urls = std::collections::BTreeSet::new();
    for package in packages.as_array()? {
        let Some(repositories) = package
            .get("repositories")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for repository in repositories {
            let Some(url) = repository.as_str() else {
                continue;
            };
            if url != "lib/apk/db/installed" {
                urls.insert(url.to_owned());
            }
        }
    }
    Some(urls)
}

fn is_apk_backend() -> bool {
    cfg!(feature = "apk")
}

fn apk_repository_files() -> Vec<(std::path::PathBuf, bool)> {
    let mut paths = Vec::new();
    for (path, vendor) in [
        ("/etc/apk/repositories", false),
        ("/etc/apk/repositories.d", false),
        ("/usr/lib/apk/repositories.d", true),
        ("/usr/share/apk/repositories.d", true),
    ] {
        let path = std::path::Path::new(path);
        if path.is_file() {
            paths.push((path.to_path_buf(), vendor));
        } else if let Ok(entries) = std::fs::read_dir(path) {
            paths.extend(
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|entry| entry.is_file())
                    // apk reads only `*.list` there (not our lock file).
                    .filter(|entry| entry.extension().is_some_and(|e| e == "list"))
                    .map(|entry| (entry, vendor)),
            );
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    paths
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
        confirm_remove_repo(Some(&inner.dlg), &url, move |confirmed| {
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

/// The APK-only parts of the add form: index format and optional signing key.
#[cfg(feature = "apk")]
#[derive(Clone)]
struct ApkAddForm {
    format: gtk::DropDown,
    picked: PickedKey,
    status: gtk::Label,
    clear: gtk::Button,
    row: gtk::Box,
    /// Bumped by every pick and every reset, so a read that finishes after
    /// either is discarded.
    read_seq: Rc<std::cell::Cell<u32>>,
    /// True while a picked key is still being read; Add waits for it so the
    /// repository is never added without the key the user just chose.
    reading: Rc<std::cell::Cell<bool>>,
}

#[cfg(feature = "apk")]
impl ApkAddForm {
    fn new(dlg: &gtk::Window) -> Self {
        use crate::backend::apk_key::{read_key, ApkKey};
        let format = gtk::DropDown::from_strings(&["APKINDEX (v2, default)", "Packages.adb (v3)"]);
        format.set_tooltip_text(Some(
            "Which index the repository publishes: APKINDEX.tar.gz (v2) or Packages.adb (v3)",
        ));
        let picked: Rc<RefCell<Option<ApkKey>>> = Rc::new(RefCell::new(None));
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

    fn show_key(&self, key: crate::backend::apk_key::ApkKey) {
        self.status
            .set_text(&format!("{}\nSHA-256: {}", key.filename, key.fingerprint));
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

    fn selected_format(&self) -> crate::backend::apk_key::RepoFormat {
        use crate::backend::apk_key::RepoFormat;
        if self.format.selected() == 1 {
            RepoFormat::V3
        } else {
            RepoFormat::V2
        }
    }
}

/// Adds the repository (and key) as one helper operation, then syncs. A
/// failed sync is reported separately: the repository and key stay.
#[cfg(feature = "apk")]
fn apk_add(inner: &Rc<Inner>, entry: &gtk::Entry, form: &ApkAddForm) {
    use crate::backend::apk_key::add_repo_command;
    use crate::backend::apk_repo_line::{check_url, line};
    let url = entry.text().trim().to_string();
    if url.is_empty() {
        return;
    }
    if let Err(reason) = check_url(&url) {
        gtk::AlertDialog::builder()
            .message("Invalid repository URL")
            .detail(reason)
            .build()
            .show(Some(&inner.dlg));
        return;
    }
    if form.reading.get() {
        gtk::AlertDialog::builder()
            .message("Signing key still loading")
            .detail("Wait for the key to finish loading, or clear it, then add the repository.")
            .build()
            .show(Some(&inner.dlg));
        return;
    }
    let format = form.selected_format();
    let key = form.picked.borrow().clone();
    let shown = line(format, &url);
    let confirm_key = key
        .as_ref()
        .map(|k| (k.filename.as_str(), k.fingerprint.as_str()));
    let (inner, entry, form) = (inner.clone(), entry.clone(), form.clone());
    let parent = inner.dlg.clone();
    confirm_add_repo(Some(&parent), &shown, confirm_key, {
        let key = key.clone();
        move |confirmed| {
            if !confirmed {
                return;
            }
            let commands = vec![add_repo_command(format, &url, key.as_ref())];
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

pub fn show(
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

#[cfg(test)]
mod tests {
    use super::*;

    struct RepoFixture(std::path::PathBuf);

    impl RepoFixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "caerus-ui-repos-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |duration| duration.as_nanos())
            ));
            std::fs::create_dir_all(path.join("etc")).expect("create fixture etc directory");
            std::fs::create_dir_all(path.join("vendor")).expect("create fixture vendor directory");
            Self(path)
        }

        fn etc(&self) -> std::path::PathBuf {
            self.0.join("etc")
        }

        fn vendor(&self) -> std::path::PathBuf {
            self.0.join("vendor")
        }
    }

    impl Drop for RepoFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn repo_scan_aggregates_enabled_duplicates_and_normalizes_whitespace() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        std::fs::write(
            fixture.etc().join("10-first.conf"),
            format!("#repository={url}\n"),
        )
        .expect("write first local fixture");
        std::fs::write(
            fixture.etc().join("90-shadow.conf"),
            format!("repository={url}  \nlocal-setting=keep\n"),
        )
        .expect("write shadowing local fixture");
        std::fs::write(
            fixture.vendor().join("90-shadow.conf"),
            format!("repository={url}\n"),
        )
        .expect("write vendor fixture");

        let repos = scan_configured_repos_in(
            fixture.etc().to_str().expect("fixture path is UTF-8"),
            fixture.vendor().to_str().expect("fixture path is UTF-8"),
        );

        assert_eq!(repos, vec![(url.to_string(), true, true)]);
    }

    #[test]
    fn repo_with_effective_vendor_duplicate_is_not_removable_from_local_copy() {
        let fixture = RepoFixture::new();
        let url = "https://repo.example/current";
        std::fs::write(
            fixture.etc().join("10-local.conf"),
            format!("#repository={url}\n"),
        )
        .expect("write local fixture");
        std::fs::write(
            fixture.vendor().join("20-vendor.conf"),
            format!("repository={url}\n"),
        )
        .expect("write vendor fixture");

        let repos = scan_configured_repos_in(
            fixture.etc().to_str().expect("fixture path is UTF-8"),
            fixture.vendor().to_str().expect("fixture path is UTF-8"),
        );

        assert_eq!(repos, vec![(url.to_string(), false, true)]);
    }

    #[test]
    fn apk_owned_lines_skip_comments_and_blanks() {
        assert_eq!(
            apk_owned_lines("# Managed\n\n  https://a/x  \nhttps://b/y\n"),
            ["https://a/x", "https://b/y"]
        );
    }

    // `apk query --fields repositories` prints base URLs (database.c, v3.0.0).
    #[cfg(feature = "apk")]
    #[test]
    fn apk_merge_hides_only_an_unambiguous_owned_match() {
        let base = |u: &str| u.to_string();
        let rows = merge_apk_repos(
            [base("https://a/x"), base("https://sys/main")],
            &[base("v2 https://a/x/")],
            &[],
        );
        assert_eq!(
            rows,
            [
                ("https://sys/main".to_string(), false, true),
                ("v2 https://a/x/".to_string(), true, true),
            ]
        );
    }

    #[cfg(feature = "apk")]
    #[test]
    fn apk_merge_keeps_a_system_v2_source_next_to_our_v3_at_the_same_url() {
        let base = |u: &str| u.to_string();
        let rows = merge_apk_repos(
            [base("https://h/main")],
            &[base("v3 https://h/main")],
            &[base("https://h/main")],
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.contains(&("https://h/main".to_string(), false, true)));
        assert!(rows.contains(&("v3 https://h/main".to_string(), true, true)));
        // Both formats owned at one base: ambiguous as well.
        let rows = merge_apk_repos(
            [base("https://h/main")],
            &[base("v2 https://h/main"), base("v3 https://h/main")],
            &[],
        );
        assert_eq!(rows.len(), 3, "{rows:?}");
    }

    #[cfg(feature = "apk")]
    #[test]
    fn apk_merge_never_hides_a_repository_that_shares_a_prefix() {
        let base = |u: &str| u.to_string();
        let rows = merge_apk_repos(
            [
                base("https://example.org/main-debug"),
                base("https://example.org/main"),
            ],
            &[base("v2 https://example.org/main")],
            &[],
        );
        let urls: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
        assert!(urls.contains(&"https://example.org/main-debug"));
        assert!(urls.contains(&"v2 https://example.org/main"));
        assert!(!urls.contains(&"https://example.org/main"));
    }

    #[test]
    fn fingerprint_parsed_from_helper_log() {
        assert_eq!(
            fingerprint_from_log("LOG Fingerprint: 3D:22:2E:EB:26:A5:15:A8").as_deref(),
            Some("3d:22:2e:eb:26:a5:15:a8")
        );
        assert_eq!(fingerprint_from_log("LOG Fingerprint: nope"), None);
        assert_eq!(fingerprint_from_log("LOG syncing"), None);
    }
}
