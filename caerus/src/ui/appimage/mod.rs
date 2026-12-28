// SPDX-License-Identifier: GPL-3.0-or-later
//! What can be done with AppImages, and how far each action is. It asks its
//! questions in dialogs but owns no page: views show what it reports. All of
//! it is user-scope, with no privileged session.
mod add;
mod checks;
pub(crate) mod icons;
mod install;
mod options;

pub(crate) use add::foreign_section;

use crate::backend::appimage::{list_integrated, remove, AppImageApp};
use crate::backend::appimage_foreign::{scan_user, ForeignAppImage};
use crate::backend::appimage_hub::HubApp;
use crate::backend::appimage_update::{
    check_update, prepare_update, PreparedUpdate, Release, UpdateCheck, UpdateProgress,
};
use crate::ui::dialog_util::{confirm, run_async, run_async_unfinished, Confirm, Line};
use checks::{CheckStatus, Checks};
use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The latest progress of a download, written by its worker thread.
pub(crate) type Progress = Arc<Mutex<Option<UpdateProgress>>>;

fn report(progress: &Progress, now: UpdateProgress) {
    if let Ok(mut current) = progress.lock() {
        *current = Some(now);
    }
}

#[derive(Clone)]
enum Busy {
    Removing,
    Updating(Progress),
}

/// What an installed app is busy with, or what is known about its updates.
pub(crate) enum AppStatus {
    Idle,
    /// A launcher left behind by a partial removal, or an AppImage deleted
    /// by hand: it can't run or update, but Remove cleans it up.
    Missing,
    Checking,
    Checked(UpdateCheck),
    Updating(Progress),
    Removing,
}

/// The install of a catalogue app.
#[derive(Clone)]
pub(crate) enum Job {
    Running(Progress),
    Failed(String),
}

/// An install job's key: the repository and the feed entry, since one
/// repository can publish several of the feed's products.
pub(crate) fn repo_key(app: &HubApp) -> String {
    let (owner, repo) = &app.github;
    format!(
        "{}/{}#{}",
        owner.to_lowercase(),
        repo.to_lowercase(),
        app.name
    )
}

/// A question whose safe answer, Cancel, is the default.
struct Ask<'a> {
    message: &'a str,
    detail: &'a str,
    action: &'a str,
}

fn ask(parent: Option<&gtk::Window>, question: &Ask, done: impl FnOnce(bool) + 'static) {
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message(question.message)
        .detail(question.detail)
        .buttons(["Cancel", question.action])
        .cancel_button(0)
        .default_button(0)
        .build();
    dialog.choose(parent, gio::Cancellable::NONE, move |choice| {
        done(choice.ok() == Some(1));
    });
}

/// Apps are known by their desktop path, a stable ID: a removal and an update
/// of the same app must never overlap, or a late update would recreate a
/// just-removed app.
#[derive(Default)]
pub(crate) struct Actions {
    apps: RefCell<Vec<AppImageApp>>,
    /// AppImages on this computer that Caerus does not manage.
    foreign: RefCell<Vec<ForeignAppImage>>,
    /// How the last action ended, and whether that is an error.
    message: RefCell<Option<(String, bool)>>,
    busy: RefCell<HashMap<PathBuf, Busy>>,
    checks: RefCell<Checks>,
    jobs: RefCell<HashMap<String, Job>>,
    /// The `repo_key` each app installed in this session came from: its
    /// recorded update source may name another repository.
    origins: RefCell<HashMap<PathBuf, String>>,
    reload_request: Cell<u64>,
    changed: RefCell<Vec<Rc<dyn Fn()>>>,
}

impl Actions {
    /// `changed` runs after anything here changed, except progress.
    pub(crate) fn connect_changed(&self, changed: impl Fn() + 'static) {
        self.changed.borrow_mut().push(Rc::new(changed));
    }

    fn notify(&self) {
        let listeners = self.changed.borrow().clone();
        for changed in listeners {
            changed();
        }
    }

    pub(crate) fn apps(&self) -> Vec<AppImageApp> {
        self.apps.borrow().clone()
    }

    pub(crate) fn message(&self) -> Option<(String, bool)> {
        self.message.borrow().clone()
    }

    pub(crate) fn job(&self, key: &str) -> Option<Job> {
        self.jobs.borrow().get(key).cloned()
    }

    pub(crate) fn origin(&self, app: &AppImageApp) -> Option<String> {
        self.origins.borrow().get(&app.desktop_path).cloned()
    }

    pub(crate) fn status(&self, app: &AppImageApp) -> AppStatus {
        match self.busy.borrow().get(&app.desktop_path) {
            Some(Busy::Removing) => return AppStatus::Removing,
            Some(Busy::Updating(progress)) => return AppStatus::Updating(progress.clone()),
            None => {}
        }
        if !app.has_binary() {
            return AppStatus::Missing;
        }
        match self.checks.borrow().status(app) {
            Some(CheckStatus::Running(_)) => AppStatus::Checking,
            Some(CheckStatus::Done(check)) => AppStatus::Checked(check),
            None => AppStatus::Idle,
        }
    }

    fn say(&self, message: Option<(String, bool)>) {
        self.message.replace(message);
        self.notify();
    }

    pub(crate) fn reload(self: &Rc<Self>) {
        let request = self.reload_request.get() + 1;
        self.reload_request.set(request);
        let weak = Rc::downgrade(self);
        run_async(
            || (list_integrated(), scan_user()),
            move |result| {
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                if actions.reload_request.get() != request {
                    return;
                }
                match result {
                    Ok((apps, foreign)) => {
                        actions.apps.replace(apps);
                        // The managed apps still show when the scan fails.
                        actions.foreign.replace(foreign.unwrap_or_else(|message| {
                            actions.message.replace(Some((
                                format!("Could not look for AppImages set up elsewhere: {message}"),
                                true,
                            )));
                            Vec::new()
                        }));
                    }
                    Err(message) => {
                        actions.message.replace(Some((message, true)));
                    }
                }
                actions.notify();
            },
        );
    }

    /// Claims `app` for `busy`; false, saying so, if another action has it.
    fn claim(&self, app: &AppImageApp, busy: Busy) -> bool {
        if self.is_busy(app) {
            return false;
        }
        self.busy
            .borrow_mut()
            .insert(app.desktop_path.clone(), busy);
        true
    }

    fn is_busy(&self, app: &AppImageApp) -> bool {
        let busy = self.busy.borrow().contains_key(&app.desktop_path);
        if busy {
            let name = &app.name;
            self.say(Some((
                format!("{name} is still being updated or removed; try again when that finishes"),
                true,
            )));
        }
        busy
    }

    pub(crate) fn launch(self: &Rc<Self>, app: &AppImageApp, display: gtk::gdk::Display) {
        let weak = Rc::downgrade(self);
        let to_read = app.clone();
        let app = app.clone();
        run_async(
            move || to_read.launch_entry(),
            move |result| {
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                // Changed or going away since the click.
                if matches!(actions.status(&app), AppStatus::Removing)
                    || !actions.apps.borrow().contains(&app)
                {
                    return;
                }
                let entry = result.and_then(|entry| entry);
                // The app's launcher no longer matches the file: reload so
                // the next click uses the current one.
                let stale = entry.is_err();
                let result = entry.and_then(|entry| {
                    let key_file = glib::KeyFile::new();
                    key_file
                        .load_from_data(&entry, glib::KeyFileFlags::NONE)
                        .map_err(|e| e.to_string())?;
                    let info = gio::DesktopAppInfo::from_keyfile(&key_file)
                        .ok_or_else(|| "invalid desktop entry".to_string())?;
                    let context = display.app_launch_context();
                    info.launch(&[], Some(&context)).map_err(|e| e.to_string())
                });
                actions.say(
                    result
                        .err()
                        .map(|e| (format!("could not launch {}: {e}", app.name), true)),
                );
                if stale {
                    actions.reload();
                }
            },
        );
    }

    pub(crate) fn edit_launch_options(
        self: &Rc<Self>,
        app: &AppImageApp,
        parent: Option<&gtk::Window>,
    ) {
        if !self.is_busy(app) {
            options::show(parent, self, app);
        }
    }

    pub(crate) fn check(self: &Rc<Self>, app: &AppImageApp) {
        let request = self.checks.borrow_mut().begin(app);
        self.notify();
        let weak = Rc::downgrade(self);
        let to_check = app.clone();
        let app = app.clone();
        run_async(
            move || check_update(&to_check),
            move |result| {
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                // A spawn failure or a worker panic is reported the same
                // way a check that ran but failed is.
                let result = result.unwrap_or_else(UpdateCheck::CheckFailed);
                // Dropped if the app was removed or updated meanwhile.
                let wanted = actions.checks.borrow_mut().finish(&app, request, result);
                if wanted {
                    actions.notify();
                }
            },
        );
    }

    /// Applies the release the last check of `app` found.
    pub(crate) fn update(self: &Rc<Self>, app: &AppImageApp, parent: Option<&gtk::Window>) {
        let Some(release) = self.checks.borrow().release(app) else {
            return;
        };
        if release.sha256.is_some() {
            return self.start_update(app, release, parent);
        }
        let question = Ask {
            message: "Update without a digest check?",
            detail: &format!(
                "The {} release of {} publishes no SHA-256 digest, so Caerus cannot check \
                 that the download is the file the project published.",
                release.tag, app.name
            ),
            action: "Update Anyway",
        };
        let weak = Rc::downgrade(self);
        let app = app.clone();
        let window = parent.cloned();
        ask(parent, &question, move |yes| {
            if let Some(actions) = weak.upgrade().filter(|_| yes) {
                actions.start_update(&app, release, window.as_ref());
            }
        });
    }

    fn start_update(
        self: &Rc<Self>,
        app: &AppImageApp,
        release: Release,
        parent: Option<&gtk::Window>,
    ) {
        let progress = Progress::default();
        if !self.claim(app, Busy::Updating(progress.clone())) {
            return;
        }
        self.say(None);
        let to_update = app.clone();
        let id = app.desktop_path.clone();
        let weak = Rc::downgrade(self);
        let parent = parent.map(gtk::prelude::ObjectExt::downgrade);
        let reporter = progress.clone();
        run_async_unfinished(
            move || prepare_update(&to_update, &release, &|p| report(&reporter, p)),
            move |result| {
                let Some(actions) = weak.upgrade() else {
                    return;
                };
                let staged = match result.and_then(|r| r) {
                    Ok(PreparedUpdate::Installed(app)) => {
                        return actions.finish_update(&id, Ok(Some(app)));
                    }
                    Ok(PreparedUpdate::NeedsRuntimeConsent(staged)) => staged,
                    Err(message) => return actions.finish_update(&id, Err(message)),
                };
                let Some(parent) = parent.and_then(|parent| parent.upgrade()) else {
                    return actions.finish_update(&id, Ok(None));
                };
                let detail = staged.detail();
                let question = Ask {
                    message: "Run this AppImage update?",
                    detail: &detail,
                    action: "Run and Update",
                };
                ask(Some(&parent), &question, move |yes| {
                    if !yes {
                        return actions.finish_update(&id, Ok(None));
                    }
                    report(&progress, UpdateProgress::Installing);
                    run_async_unfinished(
                        move || staged.install_with_runtime_consent(),
                        move |result| {
                            actions.finish_update(&id, result.and_then(|r| r).map(Some));
                        },
                    );
                });
            },
        );
    }

    fn finish_update(self: &Rc<Self>, id: &Path, result: Result<Option<AppImageApp>, String>) {
        self.busy.borrow_mut().remove(id);
        match result {
            Ok(Some(app)) => {
                self.checks.borrow_mut().forget(id);
                self.say(Some((format!("Updated {}", app.name), false)));
            }
            Ok(None) => self.notify(),
            Err(message) => self.say(Some((message, true))),
        }
        self.reload();
    }

    pub(crate) fn remove(self: &Rc<Self>, app: &AppImageApp, parent: Option<&gtk::Window>) {
        if self.is_busy(app) {
            return;
        }
        let question = Confirm {
            title: "Remove AppImage?",
            body: &[
                Line::Text(
                    "The AppImage file, its desktop entry, and its icon will be moved to the \
                     trash.",
                ),
                Line::Detail(&app.name),
            ],
            action: "Remove",
            destructive: true,
        };
        let weak = Rc::downgrade(self);
        let app = app.clone();
        confirm(parent, &question, move |confirmed| {
            let Some(actions) = weak.upgrade().filter(|_| confirmed) else {
                return;
            };
            // An update may have started while the dialog was open.
            if !actions.claim(&app, Busy::Removing) {
                return;
            }
            let id = app.desktop_path.clone();
            // A running check's result would describe a removed app.
            actions.checks.borrow_mut().forget(&id);
            actions.notify();
            // `remove` runs `gio trash` subprocesses.
            run_async_unfinished(
                move || remove(&app),
                move |result| {
                    let Some(actions) = weak.upgrade() else {
                        return;
                    };
                    actions.busy.borrow_mut().remove(&id);
                    let error = result.and_then(|r| r).err();
                    if error.is_none() {
                        actions.origins.borrow_mut().remove(&id);
                        // Gone at once: the page must not offer it again.
                        actions
                            .apps
                            .borrow_mut()
                            .retain(|app| app.desktop_path != id);
                    }
                    actions.say(error.map(|message| (message, true)));
                    actions.reload();
                },
            );
        });
    }
}

#[cfg(test)]
impl Actions {
    /// Lists `apps` and `foreign` without looking at the computer.
    pub(crate) fn set_for_test(&self, apps: Vec<AppImageApp>, foreign: Vec<ForeignAppImage>) {
        self.apps.replace(apps);
        self.foreign.replace(foreign);
        self.notify();
    }

    pub(crate) fn updating_for_test(&self, app: &AppImageApp) {
        let busy = Busy::Updating(Progress::default());
        self.busy
            .borrow_mut()
            .insert(app.desktop_path.clone(), busy);
        self.notify();
    }

    pub(crate) fn checked_for_test(&self, app: &AppImageApp, check: UpdateCheck) {
        let request = self.checks.borrow_mut().begin(app);
        self.checks.borrow_mut().finish(app, request, check);
        self.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::appimage::InstallIdentity;

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn only_the_named_button_is_a_yes() {
        fn button(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>() {
                if button.label().as_deref() == Some(label) {
                    return Some(button.clone());
                }
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(found) = button(&widget, label) {
                    return Some(found);
                }
                child = widget.next_sibling();
            }
            None
        }
        crate::ui::run_on_gtk_thread(|| {
            let parent = gtk::Window::new();
            parent.present();
            for (press, expected) in [("Cancel", false), ("Run", true)] {
                let answer = Rc::new(Cell::new(None));
                let question = Ask {
                    message: "Run it?",
                    detail: "",
                    action: "Run",
                };
                let answered = answer.clone();
                ask(Some(&parent), &question, move |yes| answered.set(Some(yes)));
                let context = glib::MainContext::default();
                let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
                let mut pressed = false;
                while answer.get().is_none() && std::time::Instant::now() < end {
                    let windows = gtk::Window::list_toplevels();
                    let found = windows.iter().find_map(|window| button(window, press));
                    if let (Some(button), false) = (found, pressed) {
                        button.emit_clicked();
                        pressed = true;
                    }
                    context.iteration(false);
                }
                assert_eq!(answer.get(), Some(expected), "{press}");
            }
        });
    }

    fn app() -> AppImageApp {
        let me = std::env::current_exe().unwrap();
        AppImageApp {
            name: "App".into(),
            desktop_path: "/nonexistent/app.desktop".into(),
            appimage_path: me.clone(),
            update_source: "github:a/b@latest:*.AppImage".into(),
            version: "v1".into(),
            identity: InstallIdentity::for_fixture(&me),
            ..Default::default()
        }
    }

    fn release(sha256: Option<String>) -> Release {
        Release {
            tag: "v2".into(),
            // Refused by curl's protocol list: nothing is fetched.
            download_url: "file:///nonexistent/a.AppImage".into(),
            revision: String::new(),
            sha256,
            size: None,
        }
    }

    #[test]
    fn status_puts_running_work_first() {
        let actions = Actions::default();
        let app = app();
        assert!(matches!(actions.status(&app), AppStatus::Idle));
        actions.checked_for_test(&app, UpdateCheck::Available(release(None)));
        assert!(matches!(actions.status(&app), AppStatus::Checked(_)));
        assert!(actions.claim(&app, Busy::Removing));
        assert!(matches!(actions.status(&app), AppStatus::Removing));
        assert!(!actions.claim(&app, Busy::Removing), "never two at once");
        actions.busy.borrow_mut().clear();
        let changed = AppImageApp {
            version: "v2".into(),
            ..app
        };
        assert!(matches!(actions.status(&changed), AppStatus::Idle));
        let gone = AppImageApp {
            identity: InstallIdentity::default(),
            ..changed
        };
        assert!(matches!(actions.status(&gone), AppStatus::Missing));
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_update_without_a_digest_asks_before_downloading() {
        crate::ui::run_on_gtk_thread(|| {
            for (sha256, starts) in [(None, false), (Some("ab".to_string()), true)] {
                let actions = Rc::new(Actions::default());
                let app = app();
                actions.checked_for_test(&app, UpdateCheck::Available(release(sha256)));
                actions.update(&app, None);
                assert_eq!(
                    matches!(actions.status(&app), AppStatus::Updating(_)),
                    starts
                );
            }
        });
    }
}
