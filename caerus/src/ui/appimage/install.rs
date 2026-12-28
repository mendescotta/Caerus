//! Installing a catalogue app from its latest GitHub release.
use super::{ask, repo_key, Actions, Ask, Job, Progress};
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{
    candidate_assets, prepare_install, product_assets, HubApp, PreparedInstall,
};
use crate::backend::appimage_update::{fetch_release, ReleaseAsset, UpdateProgress};
use crate::ui::dialog_util::{modal_window, run_async, run_async_unfinished};
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Why an install stopped when no window was left to ask in.
const NO_WINDOW: &str = "Caerus needs to ask before installing, but its window is gone; try again.";

/// Whether to ask before installing an asset whose download cannot be
/// checked against a published digest.
fn needs_digest_confirmation(asset: &ReleaseAsset) -> bool {
    asset.release.sha256.is_none()
}

/// An asset as the chooser lists it: name, size, and a missing digest.
fn asset_label(asset: &ReleaseAsset) -> String {
    let mut notes = Vec::new();
    if let Some(size) = asset.release.size {
        notes.push(glib::format_size(size).to_string());
    }
    if needs_digest_confirmation(asset) {
        notes.push("no published SHA-256 digest".to_string());
    }
    if notes.is_empty() {
        asset.name.clone()
    } else {
        format!("{} ({})", asset.name, notes.join(", "))
    }
}

impl Actions {
    /// `products` are the names of the catalogue entries sharing `app`'s
    /// repository, its own included.
    pub fn install(
        self: &Rc<Self>,
        app: &HubApp,
        products: Vec<String>,
        parent: Option<&gtk::Window>,
    ) {
        let (Some(key), Some((owner, repo))) = (repo_key(app), app.github.clone()) else {
            return;
        };
        if matches!(self.job(&key), Some(Job::Running(_))) {
            return;
        }
        let progress = Progress::default();
        self.jobs
            .borrow_mut()
            .insert(key.clone(), Job::Running(progress.clone()));
        self.notify();
        let install = Install {
            actions: Rc::downgrade(self),
            key,
            app: app.clone(),
            progress,
            parent: parent.map(gtk::prelude::ObjectExt::downgrade),
        };
        run_async(
            move || fetch_release(&owner, &repo, "latest"),
            move |result| match result.and_then(|r| r) {
                Ok(assets) => install.choose(&assets, &products),
                Err(e) => install.finish(Err(e)),
            },
        );
    }

    fn installed(self: &Rc<Self>, key: &str, result: Result<Option<AppImageApp>, String>) {
        match result {
            Ok(Some(app)) => {
                self.jobs.borrow_mut().remove(key);
                self.origins
                    .borrow_mut()
                    .insert(app.desktop_path.clone(), key.to_owned());
                // Listed at once, so its page never offers Install again.
                let mut apps = self.apps.borrow_mut();
                apps.retain(|other| other.desktop_path != app.desktop_path);
                apps.push(app);
                drop(apps);
                self.reload();
            }
            Ok(None) => {
                self.jobs.borrow_mut().remove(key);
            }
            Err(message) => {
                self.jobs
                    .borrow_mut()
                    .insert(key.to_owned(), Job::Failed(message));
            }
        }
        self.notify();
    }
}

/// One install, from its release onwards.
struct Install {
    actions: Weak<Actions>,
    key: String,
    app: HubApp,
    progress: Progress,
    parent: Option<glib::WeakRef<gtk::Window>>,
}

impl Install {
    fn finish(&self, result: Result<Option<AppImageApp>, String>) {
        if let Some(actions) = self.actions.upgrade() {
            actions.installed(&self.key, result);
        }
    }

    /// The window to ask in; without one the install has failed.
    fn window(&self) -> Option<gtk::Window> {
        let window = self.parent.as_ref().and_then(glib::WeakRef::upgrade);
        if window.is_none() {
            self.finish(Err(NO_WINDOW.to_string()));
        }
        window
    }

    fn choose(self, assets: &[ReleaseAsset], products: &[String]) {
        // Every asset name of the release, for the recorded update pattern.
        let names: Vec<String> = assets.iter().map(|a| a.name.clone()).collect();
        let arch = std::env::consts::ARCH;
        let products: Vec<&str> = products.iter().map(String::as_str).collect();
        let candidates = product_assets(&candidate_assets(assets, arch), &self.app.name, &products);
        match candidates[..] {
            [] => {
                let (owner, repo) = self.app.github.clone().unwrap_or_default();
                self.finish(Err(format!(
                    "The latest release has no AppImage for {arch}: \
                     see https://github.com/{owner}/{repo}/releases/latest"
                )));
            }
            [asset] => self.confirm_then_download(asset.clone(), names),
            _ => {
                let Some(window) = self.window() else { return };
                let name = self.app.name.clone();
                let candidates = candidates.into_iter().cloned().collect();
                choose_asset(&window, &name, candidates, move |chosen| match chosen {
                    Some(asset) => self.confirm_then_download(asset, names),
                    None => self.finish(Ok(None)),
                });
            }
        }
    }

    /// Asks first when the asset's download cannot be checked against a
    /// published digest, the same disclosure an update gets.
    fn confirm_then_download(self, asset: ReleaseAsset, names: Vec<String>) {
        if !needs_digest_confirmation(&asset) {
            return self.download(asset, names);
        }
        let Some(window) = self.window() else { return };
        let question = Ask {
            message: "Install without a digest check?",
            detail: &format!(
                "The {} release of {} publishes no SHA-256 digest for {}, so Caerus cannot \
                 check that the download is the file the project published.",
                asset.release.tag, self.app.name, asset.name
            ),
            action: "Install Anyway",
        };
        ask(Some(&window), &question, move |yes| {
            if yes {
                self.download(asset, names);
            } else {
                self.finish(Ok(None));
            }
        });
    }

    fn download(self, asset: ReleaseAsset, names: Vec<String>) {
        let progress = self.progress.clone();
        let app = self.app.clone();
        run_async_unfinished(
            move || {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                prepare_install(&app, &asset, &names, &|p| super::report(&progress, p))
            },
            move |result| {
                let staged = match result.and_then(|r| r) {
                    Ok(PreparedInstall::Installed(app)) => return self.finish(Ok(Some(app))),
                    Ok(PreparedInstall::NeedsRuntimeConsent(staged)) => staged,
                    Err(e) => return self.finish(Err(e)),
                };
                let Some(window) = self.window() else { return };
                let detail = staged.detail();
                let question = Ask {
                    message: "Run this AppImage to install it?",
                    detail: &detail,
                    action: "Run and Install",
                };
                ask(Some(&window), &question, move |yes| {
                    if !yes {
                        return self.finish(Ok(None));
                    }
                    super::report(&self.progress, UpdateProgress::Installing);
                    run_async_unfinished(
                        move || staged.install_with_runtime_consent(),
                        move |result| self.finish(result.and_then(|r| r).map(Some)),
                    );
                });
            },
        );
    }
}

/// Asks which of several matching AppImages to install.
fn choose_asset(
    parent: &gtk::Window,
    app_name: &str,
    assets: Vec<ReleaseAsset>,
    done: impl FnOnce(Option<ReleaseAsset>) + 'static,
) {
    let (dialog, outer) = modal_window(
        &format!("Install {app_name}"),
        Some(parent),
        true,
        (480, -1),
        12,
    );
    let label = gtk::Label::new(Some(
        "This release publishes several AppImages for this machine. Choose one:",
    ));
    label.set_xalign(0.0);
    label.set_wrap(true);
    outer.append(&label);
    let list = gtk::ListBox::new();
    list.add_css_class("boxed-list");
    for asset in &assets {
        let label = gtk::Label::new(Some(&asset_label(asset)));
        label.set_xalign(0.0);
        label.set_margin_top(6);
        label.set_margin_bottom(6);
        label.set_margin_start(8);
        list.append(&label);
    }
    list.select_row(list.row_at_index(0).as_ref());
    outer.append(&list);
    let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    actions.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Cancel");
    let install = gtk::Button::with_label("Install");
    install.add_css_class("suggested-action");
    actions.append(&cancel);
    actions.append(&install);
    outer.append(&actions);
    let done = Rc::new(RefCell::new(Some(done)));
    {
        let done = done.clone();
        let dialog_ref = dialog.downgrade();
        let list = list.downgrade();
        install.connect_clicked(move |_| {
            let chosen = list
                .upgrade()
                .and_then(|list| list.selected_row())
                .and_then(|row| assets.get(usize::try_from(row.index()).ok()?).cloned());
            if let Some(done) = done.borrow_mut().take() {
                done(chosen);
            }
            if let Some(dialog) = dialog_ref.upgrade() {
                dialog.close();
            }
        });
    }
    {
        let dialog_ref = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = dialog_ref.upgrade() {
                dialog.close();
            }
        });
    }
    // Closing the window any other way cancels too.
    dialog.connect_close_request(move |_| {
        if let Some(done) = done.borrow_mut().take() {
            done(None);
        }
        glib::Propagation::Proceed
    });
    dialog.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(sha256: Option<&str>, size: Option<u64>) -> ReleaseAsset {
        ReleaseAsset {
            name: "App-x86_64.AppImage".into(),
            release: crate::backend::appimage_update::Release {
                tag: "v1".into(),
                download_url: "https://example.invalid/App".into(),
                revision: String::new(),
                sha256: sha256.map(str::to_owned),
                size,
            },
        }
    }

    #[test]
    fn assets_without_a_digest_are_disclosed() {
        assert_eq!(asset_label(&asset(Some("ab"), None)), "App-x86_64.AppImage");
        assert_eq!(
            asset_label(&asset(None, None)),
            "App-x86_64.AppImage (no published SHA-256 digest)"
        );
        assert!(
            asset_label(&asset(Some("ab"), Some(2_000_000))).starts_with("App-x86_64.AppImage (")
        );
        assert!(!needs_digest_confirmation(&asset(Some("ab"), None)));
        assert!(needs_digest_confirmation(&asset(None, None)));
    }
}
