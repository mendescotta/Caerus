// SPDX-License-Identifier: GPL-3.0-or-later
//! Update checks, each tied to the exact install it was started for.
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_update::{Release, UpdateCheck};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where an app's update check stands.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum CheckStatus {
    /// Running; the number identifies this request.
    Running(u64),
    Done(UpdateCheck),
}

/// Update checks per installation. An entry belongs to the exact install
/// it was started for (the whole `AppImageApp`, not only its desktop path,
/// which a later install of the same name reuses), and a running check's
/// result is accepted only while its entry is still the one it started:
/// removing or updating the app forgets the entry, so a late result is
/// dropped instead of being offered to whatever is installed by then.
#[derive(Default)]
pub(super) struct Checks {
    next_request: u64,
    entries: HashMap<PathBuf, (AppImageApp, CheckStatus)>,
}

impl Checks {
    /// Starts a check for `app`; returns its request number.
    pub(super) fn begin(&mut self, app: &AppImageApp) -> u64 {
        self.next_request += 1;
        let request = self.next_request;
        self.entries.insert(
            app.desktop_path.clone(),
            (app.clone(), CheckStatus::Running(request)),
        );
        request
    }

    /// Records `result` for `request`; `false` (and nothing recorded) if
    /// that check was superseded or its app forgotten meanwhile.
    pub(super) fn finish(&mut self, app: &AppImageApp, request: u64, result: UpdateCheck) -> bool {
        match self.entries.get_mut(&app.desktop_path) {
            Some((owner, status)) if owner == app && *status == CheckStatus::Running(request) => {
                *status = CheckStatus::Done(result);
                true
            }
            _ => false,
        }
    }

    pub(super) fn forget(&mut self, id: &Path) {
        self.entries.remove(id);
    }

    /// The check for exactly this install, if any.
    pub(super) fn status(&self, app: &AppImageApp) -> Option<CheckStatus> {
        self.entries
            .get(&app.desktop_path)
            .filter(|(owner, _)| owner == app)
            .map(|(_, status)| status.clone())
    }

    /// The release the finished check for this install offers.
    pub(super) fn release(&self, app: &AppImageApp) -> Option<Release> {
        match self.status(app)? {
            CheckStatus::Done(check) => check.release().cloned(),
            CheckStatus::Running(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn github_app(path: &str, version: &str) -> AppImageApp {
        AppImageApp {
            name: "App".into(),
            desktop_path: "/apps/app-appimage.desktop".into(),
            appimage_path: path.into(),
            update_source: "github:me/app@latest:*.AppImage".into(),
            version: version.into(),
            ..Default::default()
        }
    }

    fn found(tag: &str) -> UpdateCheck {
        UpdateCheck::Available(Release {
            tag: tag.into(),
            download_url: format!("https://example.com/{tag}.AppImage"),
            revision: String::new(),
            sha256: None,
            size: None,
        })
    }

    #[test]
    fn a_late_check_never_reaches_an_app_installed_under_the_same_name() {
        let mut checks = Checks::default();
        let old = github_app("/apps/app-appimage.appimage", "v1");
        let request = checks.begin(&old);
        // Removed while the check runs, then a same-named AppImage added:
        // the same desktop path, a different install.
        checks.forget(&old.desktop_path);
        let new = github_app("/apps/app-appimage.appimage", "v5");
        assert!(!checks.finish(&old, request, found("v2")));
        assert_eq!(checks.status(&new), None);
        assert_eq!(checks.release(&new), None, "no Update from the old result");
    }

    #[test]
    fn a_result_is_offered_only_to_the_install_it_was_checked_for() {
        let mut checks = Checks::default();
        let app = github_app("/apps/a.appimage", "v1");
        let request = checks.begin(&app);
        assert_eq!(checks.status(&app), Some(CheckStatus::Running(request)));
        assert_eq!(checks.release(&app), None, "no Update while checking");
        assert!(checks.finish(&app, request, found("v2")));
        assert_eq!(checks.release(&app).unwrap().tag, "v2");
        // The same path now holding another version (updated elsewhere).
        let other = github_app("/apps/a.appimage", "v2");
        assert_eq!(checks.release(&other), None);
    }

    #[test]
    fn only_the_newest_check_for_an_app_is_kept() {
        let mut checks = Checks::default();
        let app = github_app("/apps/a.appimage", "v1");
        let first = checks.begin(&app);
        let second = checks.begin(&app);
        assert!(checks.finish(&app, second, found("v3")));
        assert!(!checks.finish(&app, first, UpdateCheck::CheckFailed("x".into())));
        assert_eq!(checks.release(&app).unwrap().tag, "v3");
    }
}
