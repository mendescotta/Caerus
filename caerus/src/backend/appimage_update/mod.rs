// SPDX-License-Identifier: GPL-3.0-or-later
//! GitHub-sourced update checking and applying. Per the design doc, only
//! GitHub-sourced updates can be auto-applied; other embedded sources are
//! reported as unsupported rather than faked.

mod github;
#[cfg(test)]
mod tests;

use crate::backend::appimage::{self, AppImageApp};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use github::check_github;
pub(crate) use github::valid_github_name;
pub use github::{fetch_release, picks_exactly, ReleaseAsset};
use std::process::Command;

/// A release asset a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub download_url: String,
    /// Identifies the asset's content (`<id>@<updated_at>` from the GitHub
    /// API), so a rolling release such as `continuous`, which replaces its
    /// asset under an unchanged tag, is still seen to have changed. Empty
    /// when the API reported neither. It is the revision seen at check
    /// time: when the asset is replaced again between Check and Apply, the
    /// new file fails the digest check (`sha256` is from check time too)
    /// and nothing is installed; checking again picks up the new build.
    pub revision: String,
    /// The asset's SHA-256 digest (lowercase hex) as GitHub publishes it,
    /// checked against the download before anything is installed. `None`
    /// for assets uploaded before GitHub started recording digests.
    pub sha256: Option<String>,
    /// The asset's size in bytes, when the API reported it; lets download
    /// progress be shown as a fraction.
    pub size: Option<u64>,
}

/// Where an `apply_update` is, reported as it goes so the UI can show it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum UpdateProgress {
    /// `downloaded` bytes so far, of `total` when the size is known.
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    /// Checking the download against its published digest.
    Verifying,
    AwaitingRuntimeConsent,
    /// Swapping the new AppImage, desktop entry and icon into place.
    Installing,
}

impl UpdateProgress {
    /// Completion as 0.0–1.0, or `None` while it can't be told (a download
    /// of unknown size).
    pub fn fraction(self) -> Option<f64> {
        match self {
            UpdateProgress::Downloading {
                downloaded,
                total: Some(total),
            } if total > 0 => Some((downloaded as f64 / total as f64).min(1.0)),
            UpdateProgress::Downloading { .. } => None,
            UpdateProgress::Verifying
            | UpdateProgress::AwaitingRuntimeConsent
            | UpdateProgress::Installing => Some(1.0),
        }
    }

    pub fn describe(self) -> String {
        match self {
            UpdateProgress::Downloading {
                downloaded,
                total: Some(total),
            } => format!(
                "Downloading… {} of {}",
                human_size(downloaded),
                human_size(total)
            ),
            UpdateProgress::Downloading { downloaded, .. } => {
                format!("Downloading… {}", human_size(downloaded))
            }
            UpdateProgress::AwaitingRuntimeConsent => {
                "Waiting for permission to run the update…".into()
            }
            UpdateProgress::Verifying => "Verifying download…".to_string(),
            UpdateProgress::Installing => "Installing…".to_string(),
        }
    }
}

fn human_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    UpToDate,
    Available(Release),
    /// A release was found, but there's no recorded `current_version` to
    /// compare it against (the app was integrated, never updated through
    /// Caerus). Distinct from `UpToDate`: unlike that case, applying this
    /// release is exactly how the gap gets closed, so the UI must still
    /// offer Apply for it — treating this as `UpToDate` would mean a
    /// freshly integrated GitHub-sourced app can never update, since
    /// nothing else ever gives it a `version` to compare future checks
    /// against. Also reported when the tag matches but the install
    /// predates asset revisions being recorded, so a replaced asset can't
    /// be ruled out.
    VersionUnknown(Release),
    UnsupportedSource,
    /// The AppImage carries no update information at all, so there is
    /// nothing to check against. Never reported as `UpToDate`.
    NoSource,
    CheckFailed(String),
}

impl UpdateCheck {
    /// The release this check found, if any — `Available` and
    /// `VersionUnknown` both carry one and are handled identically by the
    /// UI (show Apply, apply this tag/url); only the status text differs.
    pub fn release(&self) -> Option<&Release> {
        match self {
            UpdateCheck::Available(release) | UpdateCheck::VersionUnknown(release) => Some(release),
            UpdateCheck::UpToDate
            | UpdateCheck::UnsupportedSource
            | UpdateCheck::NoSource
            | UpdateCheck::CheckFailed(_) => None,
        }
    }
}

/// The protocols a download may use, redirects included. Tests also serve
/// fixtures over `file://`.
const DOWNLOAD_PROTOCOLS: &str = if cfg!(test) { "=https,file" } else { "=https" };

/// The SHA-256 of the file at `path`, as lowercase hex.
fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::Digest;
    use std::fmt::Write as _;
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            // Writing to a string cannot fail.
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

/// Checks whether a newer version is available. `GitHub`-sourced apps
/// query the GitHub releases API; any other source (a bare `zsync|<url>`
/// embedded string, or any other transport) reports `UnsupportedSource`
/// rather than a faked result — there is no mechanism yet to persist a
/// prior-seen ETag/Last-Modified to diff against. An app with no update
/// information is `NoSource`. A network or parse failure is always
/// `CheckFailed`; none of these is ever silently `UpToDate`.
pub fn check_update(app: &AppImageApp) -> UpdateCheck {
    match parse_update_source(&app.update_source) {
        UpdateSource::None => UpdateCheck::NoSource,
        UpdateSource::GitHub {
            owner,
            repo,
            tag,
            asset_glob,
        } => check_github(
            &owner,
            &repo,
            &tag,
            &asset_glob,
            &app.version,
            &app.revision,
        ),
        UpdateSource::Embedded(_) => UpdateCheck::UnsupportedSource,
    }
}

pub enum PreparedUpdate {
    Installed(AppImageApp),
    NeedsRuntimeConsent(StagedUpdate),
}

/// Keeps the exact, verified download alive while waiting for consent.
pub struct StagedUpdate {
    app: AppImageApp,
    release: Release,
    scratch: appimage::ScratchGuard,
}

impl StagedUpdate {
    fn path(&self) -> std::path::PathBuf {
        self.scratch.0.join("update.AppImage")
    }

    pub fn detail(&self) -> String {
        let integrity = if self.release.sha256.is_some() {
            "The download matched the release's published SHA-256 digest."
        } else {
            "This release has no published SHA-256 digest."
        };
        format!(
            "Caerus needs to run the downloaded {} update for {} to read its menu entry and icon.              It runs with your permissions and can access your files and the network.\n\n{}\n{}",
            self.release.tag, self.app.name, self.release.download_url, integrity
        )
    }

    pub fn install_with_runtime_consent(self) -> Result<AppImageApp, String> {
        self.install(true)
    }

    fn install(self, allow_runtime: bool) -> Result<AppImageApp, String> {
        appimage::replace(
            &self.app,
            &self.path(),
            &self.release.tag,
            &self.release.revision,
            allow_runtime,
        )
    }
}

/// Downloads `release` to `dest`, reporting progress, and checks it against
/// the release's published SHA-256 digest when there is one.
pub fn download_verified(
    release: &Release,
    dest: &std::path::Path,
    progress: &dyn Fn(UpdateProgress),
) -> Result<(), String> {
    let download_url = release.download_url.as_str();
    progress(UpdateProgress::Downloading {
        downloaded: 0,
        total: release.size,
    });
    let child = Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            DOWNLOAD_PROTOCOLS,
            "--proto-redir",
            DOWNLOAD_PROTOCOLS,
            "--connect-timeout",
            "15",
            // A stalled (not merely slow) download aborts: under 1 byte/sec
            // for 30 consecutive seconds. A fixed --max-time would also cut
            // off a large, slow-but-healthy download.
            "--speed-limit",
            "1",
            "--speed-time",
            "30",
            "-o",
        ])
        .arg(dest)
        .arg("--")
        .arg(download_url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return Err("could not run curl to download the update".to_string());
    };
    // curl's own stall timeout bounds this loop; the file's growing size
    // is the progress.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                let downloaded = std::fs::metadata(dest).map_or(0, |m| m.len());
                progress(UpdateProgress::Downloading {
                    downloaded,
                    total: release.size,
                });
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Err(e) => {
                // It may have ended already.
                let _ = child.kill();
                let _ = child.wait();
                break Err(e);
            }
        }
    };
    if !matches!(status, Ok(s) if s.success()) {
        return Err(format!("could not download the update from {download_url}"));
    }
    if let Some(expected) = &release.sha256 {
        progress(UpdateProgress::Verifying);
        let actual =
            sha256_file(dest).map_err(|e| format!("could not check the downloaded update: {e}"))?;
        if &actual != expected {
            return Err(format!(
                "the downloaded update does not match the SHA-256 digest published when \
                 it was checked (expected {expected}, got {actual}); nothing was installed. \
                 A rolling release may have replaced the file since: check for updates again"
            ));
        }
    }
    Ok(())
}

/// Downloads the release and checks its digest, when published. Static
/// extraction can proceed immediately. A runtime-only download is returned
/// without executing it so the caller can ask for consent.
pub fn prepare_update(
    app: &AppImageApp,
    release: &Release,
    progress: &dyn Fn(UpdateProgress),
) -> Result<PreparedUpdate, String> {
    let tmp_dir = appimage::unique_scratch_dir("caerus-appimage-update")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let staged = StagedUpdate {
        app: app.clone(),
        release: release.clone(),
        scratch: appimage::ScratchGuard(tmp_dir),
    };
    let tmp_path = staged.path();
    download_verified(release, &tmp_path, progress)?;
    if appimage::update_needs_runtime(app, &tmp_path)? {
        progress(UpdateProgress::AwaitingRuntimeConsent);
        return Ok(PreparedUpdate::NeedsRuntimeConsent(staged));
    }
    progress(UpdateProgress::Installing);
    staged.install(false).map(PreparedUpdate::Installed)
}
