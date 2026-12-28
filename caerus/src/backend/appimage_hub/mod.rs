// SPDX-License-Identifier: GPL-3.0-or-later
//! The AppImageHub catalogue (`appimage.github.io`): parsing, cache
//! and installing an app from its latest GitHub release. The feed is
//! untrusted data: its text is only ever shown as plain text.

mod assets;
mod feed;
#[cfg(test)]
mod tests;

use crate::backend::appimage::{
    extraction_runs_the_appimage, integrate_download, unique_scratch_dir, AppImageApp, ScratchGuard,
};
use crate::backend::appimage_update::{download_verified, ReleaseAsset, UpdateProgress};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
pub use assets::{
    belongs_to, candidate_assets, fallback_pattern, fallback_source, names_an_arch,
    names_other_arch, product_assets,
};
pub use feed::{cached_icon, fetch_feed, load_cached, parse_feed, Cached, FEED_MAX_AGE, FEED_URL};
use std::path::PathBuf;

/// One catalogue entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubApp {
    pub name: String,
    pub description: String,
    pub categories: Vec<String>,
    /// The first author the feed names.
    pub author: Option<String>,
    pub license: Option<String>,
    /// The first icon's path below the hub's `database/` directory.
    pub icon: Option<String>,
    /// `(owner, repo)` of the app's GitHub repository.
    pub github: (String, String),
}

/// Whether `a` and `b` name the same GitHub repository.
pub fn same_repo(a: &HubApp, b: &HubApp) -> bool {
    let ((a_owner, a_repo), (b_owner, b_repo)) = (&a.github, &b.github);
    a_owner.eq_ignore_ascii_case(b_owner) && a_repo.eq_ignore_ascii_case(b_repo)
}

/// The integrated app that updates from `app`'s repository, if any. When
/// the repository publishes several of the feed's `products`, only an app
/// whose recorded asset pattern belongs to `app` counts.
pub fn installed_app<'a>(
    app: &HubApp,
    products: &[&str],
    integrated: &'a [AppImageApp],
) -> Option<&'a AppImageApp> {
    let (owner, repo) = &app.github;
    integrated.iter().find(|installed| {
        matches!(
            parse_update_source(&installed.update_source),
            UpdateSource::GitHub { owner: o, repo: r, asset_glob, .. }
                if o.eq_ignore_ascii_case(owner)
                    && r.eq_ignore_ascii_case(repo)
                    && belongs_to(&asset_glob, &app.name, products)
        )
    })
}

/// A downloaded, verified hub AppImage that can only be read by running it.
pub enum PreparedInstall {
    Installed(AppImageApp),
    NeedsRuntimeConsent(StagedInstall),
}

/// Keeps the verified download alive while the user decides.
pub struct StagedInstall {
    app_name: String,
    asset: ReleaseAsset,
    /// The names of every asset of the release, for choosing the update
    /// source.
    release_assets: Vec<String>,
    path: PathBuf,
    source: String,
    _scratch: ScratchGuard,
}

impl StagedInstall {
    /// What the consent dialog says, in the update dialog's words.
    pub fn detail(&self) -> String {
        let integrity = if self.asset.release.sha256.is_some() {
            "The download matched the release's published SHA-256 digest."
        } else {
            "This release has no published SHA-256 digest."
        };
        format!(
            "Caerus needs to run the downloaded {} release of {} to read its menu entry and \
             icon. It runs with your permissions and can access your files and the network.\n\n{}\n{}",
            self.asset.release.tag, self.app_name, self.asset.release.download_url, integrity
        )
    }

    pub fn install_with_runtime_consent(self) -> Result<AppImageApp, String> {
        let release_assets: Vec<&str> = self.release_assets.iter().map(String::as_str).collect();
        integrate_download(
            &self.path,
            &self.source,
            &release_assets,
            &self.asset.release.tag,
            &self.asset.release.revision,
            true,
        )
    }
}

/// The asset's own file name, so the installed app is named after it. GitHub
/// asset names have no `/`, but the API's answer is not trusted for that.
fn download_name(asset: &ReleaseAsset) -> Result<String, String> {
    let name = asset.name.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return Err(format!("refusing the release asset name {:?}", asset.name));
    }
    Ok(name.to_owned())
}

/// Downloads `asset` of `app`'s latest release, checks its digest, and
/// integrates it when that needs nothing to run; otherwise returns it
/// staged so the caller can ask before running it.
pub fn prepare_install(
    app: &HubApp,
    asset: &ReleaseAsset,
    release_assets: &[&str],
    progress: &dyn Fn(UpdateProgress),
) -> Result<PreparedInstall, String> {
    let (owner, repo) = &app.github;
    let scratch = unique_scratch_dir("caerus-appimage-hub")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let scratch = ScratchGuard(scratch);
    let path = scratch.0.join(download_name(asset)?);
    download_verified(&asset.release, &path, progress)?;
    let source = fallback_source(
        owner,
        repo,
        &asset.name,
        &asset.release.tag,
        release_assets,
        std::env::consts::ARCH,
    );
    if extraction_runs_the_appimage(&path) {
        progress(UpdateProgress::AwaitingRuntimeConsent);
        return Ok(PreparedInstall::NeedsRuntimeConsent(StagedInstall {
            app_name: app.name.clone(),
            asset: asset.clone(),
            release_assets: release_assets.iter().map(ToString::to_string).collect(),
            path,
            source,
            _scratch: scratch,
        }));
    }
    progress(UpdateProgress::Installing);
    integrate_download(
        &path,
        &source,
        release_assets,
        &asset.release.tag,
        &asset.release.revision,
        false,
    )
    .map(PreparedInstall::Installed)
}
