//! GitHub-sourced update checking and applying. Per the design doc, only
//! GitHub-sourced updates can be auto-applied; other embedded sources are
//! reported as unsupported rather than faked.

use crate::backend::appimage::{self, AppImageApp};
use crate::backend::appimage_update_source::{
    find_matching_asset, parse_update_source, UpdateSource,
};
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

/// A release's tag and raw asset objects, from the GitHub API.
fn fetch_release_json(
    owner: &str,
    repo: &str,
    tag: &str,
) -> Result<(String, Vec<serde_json::Value>), String> {
    if !valid_github_name(owner) || !valid_github_name(repo) || !valid_github_tag(tag) {
        return Err("the update information names an invalid GitHub repository or tag".to_string());
    }
    let path = if tag == "latest" {
        "releases/latest".to_string()
    } else {
        format!("releases/tags/{}", percent_encode(tag))
    };
    let url = format!("https://api.github.com/repos/{owner}/{repo}/{path}");
    let output = match Command::new("curl")
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "30",
            &url,
        ])
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return Err(format!(
                "GitHub API request failed (exit {:?})",
                output.status.code()
            ))
        }
        Err(e) => return Err(format!("could not run curl: {e}")),
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Err("GitHub API returned invalid JSON".to_string());
    };
    let Some(tag_name) = value.get("tag_name").and_then(|v| v.as_str()) else {
        return Err("GitHub API response had no tag_name".to_string());
    };
    let assets = value
        .get("assets")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok((tag_name.to_string(), assets))
}

/// An asset's name and download URL, when the API reported both.
fn asset_name_url(asset: &serde_json::Value) -> Option<(String, String)> {
    let name = asset.get("name")?.as_str()?.to_string();
    let url = asset.get("browser_download_url")?.as_str()?.to_string();
    Some((name, url))
}

/// The `Release` for one asset of the release tagged `tag`.
fn asset_release(
    tag: &str,
    download_url: &str,
    asset: &serde_json::Value,
) -> Result<Release, String> {
    Ok(Release {
        tag: tag.to_string(),
        download_url: download_url.to_string(),
        revision: asset_revision(asset),
        sha256: asset_sha256(asset)?,
        size: asset
            .get("size")
            .and_then(serde_json::Value::as_u64)
            .filter(|&size| size > 0),
    })
}

/// One downloadable asset of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    /// `tag` is the release's; the other fields describe this asset.
    pub release: Release,
}

/// Every asset of `owner/repo`'s release `tag` (`latest` for the newest)
/// that downloads over HTTPS, in the API's order. An asset with an unusable
/// digest fails the whole lookup, as it fails an update check.
pub fn fetch_release(owner: &str, repo: &str, tag: &str) -> Result<Vec<ReleaseAsset>, String> {
    let (tag_name, raw_assets) = fetch_release_json(owner, repo, tag)?;
    let mut assets = Vec::new();
    for asset in &raw_assets {
        let Some((name, url)) = asset_name_url(asset) else {
            continue;
        };
        if !url.starts_with("https://") {
            continue;
        }
        let release = asset_release(&tag_name, &url, asset)?;
        assets.push(ReleaseAsset { name, release });
    }
    Ok(assets)
}

/// The release assets an update may pick on `arch`. A pattern that names no
/// architecture (`App-*.AppImage`, generated from an unmarked asset) would
/// otherwise accept a later release's only asset even when that is built for
/// another machine (`App-2.0-aarch64.AppImage`), so assets naming a different
/// architecture are dropped. A pattern that names one is left as written.
pub(crate) fn compatible_assets(
    assets: Vec<(String, String)>,
    asset_glob: &str,
    arch: &str,
) -> Vec<(String, String)> {
    use crate::backend::appimage_hub::{names_an_arch, names_other_arch};
    if names_an_arch(asset_glob) {
        return assets;
    }
    assets
        .into_iter()
        .filter(|(name, _)| !names_other_arch(name, arch))
        .collect()
}

/// Whether an update check on `arch` with `glob` would pick exactly
/// `asset_name` among `release_assets`, the asset names of release `tag`.
pub fn picks_exactly(
    glob: &str,
    asset_name: &str,
    release_assets: &[&str],
    tag: &str,
    arch: &str,
) -> bool {
    let assets = compatible_assets(
        release_assets
            .iter()
            .map(|name| ((*name).to_owned(), String::new()))
            .collect(),
        glob,
        arch,
    );
    find_matching_asset(&assets, glob, tag).is_ok_and(|(name, _)| name == asset_name)
}

fn check_github(
    owner: &str,
    repo: &str,
    tag: &str,
    asset_glob: &str,
    current_version: &str,
    current_revision: &str,
) -> UpdateCheck {
    let (tag_name, raw_assets) = match fetch_release_json(owner, repo, tag) {
        Ok(found) => found,
        Err(e) => return UpdateCheck::CheckFailed(e),
    };
    let assets = compatible_assets(
        raw_assets.iter().filter_map(asset_name_url).collect(),
        asset_glob,
        std::env::consts::ARCH,
    );
    let (asset_name, download_url) = match find_matching_asset(&assets, asset_glob, &tag_name) {
        Ok(found) => found,
        Err(e) => return UpdateCheck::CheckFailed(e),
    };
    if !download_url.starts_with("https://") {
        return UpdateCheck::CheckFailed(format!(
            "refusing a non-HTTPS download URL: {download_url}"
        ));
    }
    let asset = raw_assets
        .iter()
        .find(|a| a.get("name").and_then(|v| v.as_str()) == Some(asset_name.as_str()));
    let release = match asset {
        Some(asset) => match asset_release(&tag_name, download_url, asset) {
            Ok(release) => release,
            Err(e) => return UpdateCheck::CheckFailed(e),
        },
        None => Release {
            tag: tag_name,
            download_url: download_url.clone(),
            revision: String::new(),
            sha256: None,
            size: None,
        },
    };
    if current_version.is_empty() {
        // Happens right after `integrate()`, before any update has ever
        // been applied — there's no recorded version to compare against.
        // `apply_update` is the only thing that ever sets a concrete
        // version, so without this variant a freshly integrated app would
        // report `UpToDate` forever and never get a path to one.
        UpdateCheck::VersionUnknown(release)
    } else if release.tag != current_version {
        UpdateCheck::Available(release)
    } else if release.revision.is_empty() || release.revision == current_revision {
        // Same tag, and the same asset (or no asset identity to tell by).
        UpdateCheck::UpToDate
    } else if current_revision.is_empty() {
        // Same tag, but the install recorded no asset revision to compare:
        // a rolling release may have replaced the asset since.
        UpdateCheck::VersionUnknown(release)
    } else {
        // A rolling release (`continuous`, `nightly`) replaced its asset
        // under the same tag.
        UpdateCheck::Available(release)
    }
}

/// GitHub's `"digest": "sha256:<hex>"` for an asset, as lowercase hex.
/// An asset with no digest is `Ok(None)` (legacy uploads carry none). A digest
/// that is present but unusable, whether another algorithm or malformed hex,
/// is an error: skipping the check then would silently drop verification.
fn asset_sha256(asset: &serde_json::Value) -> Result<Option<String>, String> {
    let Some(digest) = asset.get("digest").filter(|d| !d.is_null()) else {
        return Ok(None);
    };
    let digest = digest
        .as_str()
        .ok_or("the release asset's digest is not a string")?;
    let hex = digest
        .strip_prefix("sha256:")
        .ok_or_else(|| format!("unsupported digest {digest:?}: only sha256 can be verified"))?;
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(Some(hex.to_ascii_lowercase()))
    } else {
        Err(format!(
            "the release asset's digest {digest:?} is malformed"
        ))
    }
}

/// A GitHub owner, repository or tag name as it may appear in an API path:
/// ASCII letters, digits and `-._+`, not `.`/`..`, at most 100 characters.
/// These come from the AppImage's embedded update information, so they are
/// checked before being put into a URL.
/// Git allows far more in a tag than in an owner or repository name
/// (`desktop/v1.2`, say); the tag is percent-encoded into the URL, so only
/// what could never be a tag is refused.
fn valid_github_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 255
        && tag != "."
        && tag != ".."
        && !tag.chars().any(char::is_control)
}

/// `value` as one URL path segment: everything but unreserved characters
/// is percent-encoded, `/` included.
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn valid_github_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._+".contains(&b))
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
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

/// `<id>@<updated_at>` for a GitHub release asset: re-uploading an asset
/// gives it a new id, and editing it in place moves `updated_at`. Empty if
/// the API reported neither.
fn asset_revision(asset: &serde_json::Value) -> String {
    let id = asset.get("id").and_then(serde_json::Value::as_u64);
    let updated = asset.get("updated_at").and_then(|v| v.as_str());
    match (id, updated) {
        (None, None) => String::new(),
        (id, updated) => format!(
            "{}@{}",
            id.map(|id| id.to_string()).unwrap_or_default(),
            updated.unwrap_or_default()
        ),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const ROLLING_RELEASE: &str = r#"#!/bin/sh
printf '{"tag_name":"continuous","assets":[{"id":7,"updated_at":"2026-01-01T00:00:00Z","name":"Other.AppImage","browser_download_url":"https://example.com/Other.AppImage"},{"id":222,"updated_at":"2026-12-02T00:00:00Z","digest":"sha256:2222222222222222222222222222222222222222222222222222222222222222","name":"App.AppImage","browser_download_url":"https://example.com/new/App.AppImage"}]}'
"#;

    fn apply_update(
        app: &AppImageApp,
        release: &Release,
        progress: &dyn Fn(UpdateProgress),
    ) -> Result<AppImageApp, String> {
        match prepare_update(app, release, progress)? {
            PreparedUpdate::Installed(updated) => Ok(updated),
            PreparedUpdate::NeedsRuntimeConsent(staged) => {
                progress(UpdateProgress::Installing);
                staged.install_with_runtime_consent()
            }
        }
    }

    fn rolling_app(revision: &str) -> AppImageApp {
        AppImageApp {
            update_source: "github:me/repo@continuous:App.AppImage".into(),
            version: "continuous".into(),
            revision: revision.into(),
            ..Default::default()
        }
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn a_rolling_release_that_replaced_its_asset_is_offered_under_the_same_tag() {
        let _guard = PathGuard::with_fake_curl("rolling-replaced", ROLLING_RELEASE);
        match check_update(&rolling_app("111@2026-11-01T00:00:00Z")) {
            UpdateCheck::Available(release) => {
                assert_eq!(release.tag, "continuous");
                assert_eq!(release.download_url, "https://example.com/new/App.AppImage");
                assert_eq!(
                    release.revision, "222@2026-12-02T00:00:00Z",
                    "the matched asset's revision, not another asset's"
                );
                assert_eq!(release.sha256.as_deref(), Some(&*"2".repeat(64)));
            }
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn a_rolling_release_with_the_recorded_asset_is_up_to_date() {
        let _guard = PathGuard::with_fake_curl("rolling-same", ROLLING_RELEASE);
        assert_eq!(
            check_update(&rolling_app("222@2026-12-02T00:00:00Z")),
            UpdateCheck::UpToDate
        );
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn a_same_tag_install_without_a_recorded_revision_still_offers_apply() {
        // Installs updated before revisions were recorded: the asset may
        // have been replaced, so Apply must stay reachable.
        let _guard = PathGuard::with_fake_curl("rolling-legacy", ROLLING_RELEASE);
        assert!(matches!(
            check_update(&rolling_app("")),
            UpdateCheck::VersionUnknown(_)
        ));
    }

    #[test]
    fn an_unmarked_pattern_skips_assets_built_for_another_arch() {
        let assets = |names: &[&str]| -> Vec<(String, String)> {
            names
                .iter()
                .map(|n| (n.to_string(), format!("https://e/{n}")))
                .collect()
        };
        let names = |found: Vec<(String, String)>| -> Vec<String> {
            found.into_iter().map(|(n, _)| n).collect()
        };
        // Only another arch's build: nothing to update to.
        let other = compatible_assets(
            assets(&["App-2.0-aarch64.AppImage"]),
            "App-*.AppImage",
            "x86_64",
        );
        assert!(find_matching_asset(&other, "App-*.AppImage", "v2.0").is_err());
        // This arch's build and an unmarked one stay candidates.
        assert_eq!(
            names(compatible_assets(
                assets(&["App-2.0-aarch64.AppImage", "App-2.0-x86_64.AppImage"]),
                "App-*.AppImage",
                "x86_64",
            )),
            ["App-2.0-x86_64.AppImage"]
        );
        assert_eq!(
            names(compatible_assets(
                assets(&["App-2.0.AppImage"]),
                "App-*.AppImage",
                "x86_64",
            )),
            ["App-2.0.AppImage"]
        );
        // A pattern naming an architecture is followed as written.
        assert_eq!(
            names(compatible_assets(
                assets(&["App-2.0-aarch64.AppImage"]),
                "App-*-aarch64.AppImage",
                "x86_64",
            )),
            ["App-2.0-aarch64.AppImage"]
        );
    }

    fn release(tag: &str, download_url: &str) -> Release {
        Release {
            tag: tag.into(),
            download_url: download_url.into(),
            revision: format!("1@{tag}"),
            sha256: None,
            size: None,
        }
    }

    struct PathGuard {
        prev: Option<std::ffi::OsString>,
        root: std::path::PathBuf,
    }

    impl PathGuard {
        fn with_fake_curl(tag: &str, script: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "caerus-appimage-update-test-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let curl = root.join("curl");
            std::fs::write(&curl, script).unwrap();
            std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
            let prev = std::env::var_os("PATH");
            let paths =
                std::iter::once(root.clone()).chain(prev.iter().flat_map(std::env::split_paths));
            std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
            Self { prev, root }
        }
    }

    impl Drop for PathGuard {
        fn drop(&mut self) {
            match self.prev.take() {
                Some(value) => std::env::set_var("PATH", value),
                None => std::env::remove_var("PATH"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Points HOME and the XDG data/cache dirs into a fresh fixture root,
    /// and on drop — panic included — restores them and removes the root,
    /// so a failing test can't leave later ones writing under it.
    struct HomeGuard {
        root: std::path::PathBuf,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl HomeGuard {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("caerus-appimage-{tag}-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("home")).unwrap();
            let saved = ["HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"]
                .into_iter()
                .map(|key| (key, std::env::var_os(key)))
                .collect();
            std::env::set_var("HOME", root.join("home"));
            std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
            std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));
            Self { root, saved }
        }
    }

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn github_source_reports_available_when_tag_differs() {
        let _guard = PathGuard::with_fake_curl(
            "available",
            r#"#!/bin/sh
printf '{"tag_name":"v2.0.0","assets":[{"name":"App-2.0.0.AppImage","browser_download_url":"https://example.com/App-2.0.0.AppImage"}]}'
"#,
        );
        let app = AppImageApp {
            update_source: "github:me/repo:App-*.AppImage".into(),
            version: "v1.0.0".into(),
            ..Default::default()
        };
        match check_update(&app) {
            UpdateCheck::Available(release) => assert_eq!(release.tag, "v2.0.0"),
            other => panic!("expected Available, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn fetch_release_lists_every_https_asset_with_its_digest_and_size() {
        let _guard = PathGuard::with_fake_curl(
            "fetch-release",
            r#"#!/bin/sh
printf '{"tag_name":"v1.0","assets":[{"id":1,"updated_at":"x","digest":"sha256:1111111111111111111111111111111111111111111111111111111111111111","size":10,"name":"App-1.0-x86_64.AppImage","browser_download_url":"https://example.com/App-1.0-x86_64.AppImage"},{"name":"App-1.0-aarch64.AppImage","browser_download_url":"https://example.com/App-1.0-aarch64.AppImage"},{"name":"notes.txt","browser_download_url":"http://example.com/notes.txt"}]}'
"#,
        );
        let assets = fetch_release("me", "app", "latest").unwrap();
        let names: Vec<_> = assets.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            ["App-1.0-x86_64.AppImage", "App-1.0-aarch64.AppImage"]
        );
        assert_eq!(
            assets[0].release.sha256.as_deref(),
            Some("1111111111111111111111111111111111111111111111111111111111111111")
        );
        assert_eq!(assets[0].release.size, Some(10));
        assert_eq!(
            assets[0].release.download_url,
            "https://example.com/App-1.0-x86_64.AppImage"
        );
        assert_eq!(assets[1].release.sha256, None);
        assert!(assets.iter().all(|a| a.release.tag == "v1.0"));
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn github_source_reports_up_to_date_when_tag_matches() {
        let _guard = PathGuard::with_fake_curl(
            "uptodate",
            r#"#!/bin/sh
printf '{"tag_name":"v1.0.0","assets":[{"name":"App-1.0.0.AppImage","browser_download_url":"https://example.com/App-1.0.0.AppImage"}]}'
"#,
        );
        let app = AppImageApp {
            update_source: "github:me/repo:App-*.AppImage".into(),
            version: "v1.0.0".into(),
            ..Default::default()
        };
        assert_eq!(check_update(&app), UpdateCheck::UpToDate);
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn github_source_reports_version_unknown_when_no_version_is_recorded() {
        let _guard = PathGuard::with_fake_curl(
            "versionunknown",
            r#"#!/bin/sh
printf '{"tag_name":"v1.0.0","assets":[{"name":"App-1.0.0.AppImage","browser_download_url":"https://example.com/App-1.0.0.AppImage"}]}'
"#,
        );
        let app = AppImageApp {
            update_source: "github:me/repo:App-*.AppImage".into(),
            version: String::new(),
            ..Default::default()
        };
        match check_update(&app) {
            UpdateCheck::VersionUnknown(release) => assert_eq!(release.tag, "v1.0.0"),
            other => panic!("expected VersionUnknown, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn github_source_check_failure_is_reported_not_swallowed() {
        let _guard = PathGuard::with_fake_curl("failure", "#!/bin/sh\nexit 1\n");
        let app = AppImageApp {
            update_source: "github:me/repo:App-*.AppImage".into(),
            ..Default::default()
        };
        assert!(matches!(check_update(&app), UpdateCheck::CheckFailed(_)));
    }

    #[test]
    fn update_information_naming_an_odd_repository_is_refused_before_any_request() {
        for source in [
            "github:me/../../orgs:App.AppImage",
            "github:me/repo@v1\n:App.AppImage",
            "github:me/repo@..:App.AppImage",
            "github:me/re po:App.AppImage",
        ] {
            let app = AppImageApp {
                update_source: source.into(),
                ..Default::default()
            };
            assert!(
                matches!(check_update(&app), UpdateCheck::CheckFailed(_)),
                "{source}"
            );
        }
    }

    #[test]
    fn tags_are_percent_encoded_not_refused() {
        assert!(valid_github_tag("desktop/v1.2"));
        assert!(valid_github_tag("v1.0+build"));
        assert!(!valid_github_tag(""));
        assert!(!valid_github_tag(".."));
        assert!(!valid_github_tag("v1\r"));
        assert_eq!(percent_encode("desktop/v1.2"), "desktop%2Fv1.2");
        assert_eq!(percent_encode("v1?x=1#y"), "v1%3Fx%3D1%23y");
        assert_eq!(percent_encode("é"), "%C3%A9");
    }

    #[test]
    fn progress_fractions_and_text() {
        let half = UpdateProgress::Downloading {
            downloaded: 5 * 1024 * 1024,
            total: Some(10 * 1024 * 1024),
        };
        assert_eq!(half.fraction(), Some(0.5));
        assert_eq!(half.describe(), "Downloading… 5.0 MB of 10.0 MB");
        let unknown = UpdateProgress::Downloading {
            downloaded: 1500,
            total: None,
        };
        assert_eq!(unknown.fraction(), None);
        assert_eq!(unknown.describe(), "Downloading… 2 KB");
        let overshoot = UpdateProgress::Downloading {
            downloaded: 20,
            total: Some(10),
        };
        assert_eq!(overshoot.fraction(), Some(1.0));
    }

    #[test]
    fn asset_digests_are_read_only_as_sha256_hex() {
        let hex = "ab".repeat(32);
        let asset = |digest: &str| serde_json::json!({ "digest": digest });
        assert_eq!(
            asset_sha256(&asset(&format!("sha256:{}", hex.to_uppercase()))),
            Ok(Some(hex.clone()))
        );
        assert!(asset_sha256(&asset(&format!("sha512:{hex}"))).is_err());
        assert!(asset_sha256(&asset("sha256:abc")).is_err());
        assert_eq!(
            asset_sha256(&serde_json::json!({ "digest": null })),
            Ok(None)
        );
        assert_eq!(asset_sha256(&serde_json::json!({})), Ok(None));
    }

    #[test]
    #[ignore = "mutates PATH; run with --ignored --test-threads=1"]
    fn a_non_https_download_url_is_refused() {
        let _guard = PathGuard::with_fake_curl(
            "plain-http",
            r#"#!/bin/sh
printf '{"tag_name":"v2","assets":[{"name":"App.AppImage","browser_download_url":"http://example.com/App.AppImage"}]}'
"#,
        );
        let app = AppImageApp {
            update_source: "github:me/repo:App.AppImage".into(),
            version: "v1".into(),
            ..Default::default()
        };
        assert!(matches!(check_update(&app), UpdateCheck::CheckFailed(_)));
    }

    #[test]
    fn embedded_source_is_unsupported_for_checking() {
        let app = AppImageApp {
            update_source: "embedded:zsync|https://example.com/App.AppImage.zsync".into(),
            ..Default::default()
        };
        assert_eq!(check_update(&app), UpdateCheck::UnsupportedSource);
    }

    #[test]
    fn no_source_is_reported_as_uncheckable_not_up_to_date() {
        let app = AppImageApp::default();
        assert_eq!(check_update(&app), UpdateCheck::NoSource);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn apply_update_preserves_update_source_and_sets_new_version() {
        let guard = HomeGuard::new("apply-update");
        let root = guard.root.clone();

        let write_fixture = |path: &std::path::Path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    cat > squashfs-root/app.desktop <<'DESKTOP_EOF'\n[Desktop Entry]\nType=Application\nName=Fixture App\nExec=AppRun\nDESKTOP_EOF\n    ;;\n  *) exit 1 ;;\nesac\n",
            )
            .unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };

        let original_path = root.join("downloads/Fixture.AppImage");
        write_fixture(&original_path);
        let installed = appimage::integrate(&original_path).unwrap();
        let entry = std::fs::read_to_string(&installed.desktop_path).unwrap();
        std::fs::write(
            &installed.desktop_path,
            entry.replace(
                "X-Caerus-UpdateSource=\n",
                "X-Caerus-UpdateSource=github:me/repo:Fixture-*.AppImage\n",
            ),
        )
        .unwrap();
        let app = appimage::list_integrated().remove(0);

        let new_path = root.join("downloads/Fixture-2.AppImage");
        write_fixture(&new_path);
        let download_url = format!("file://{}", new_path.display());

        let seen = std::cell::RefCell::new(Vec::new());
        let updated = apply_update(&app, &release("v2.0.0", &download_url), &|p| {
            seen.borrow_mut().push(p);
        })
        .unwrap();
        let seen = seen.into_inner();
        assert!(
            matches!(seen.first(), Some(UpdateProgress::Downloading { .. })),
            "{seen:?}"
        );
        assert_eq!(
            seen.last(),
            Some(&UpdateProgress::Installing),
            "progress ends with the install step"
        );
        assert!(
            !seen.contains(&UpdateProgress::Verifying),
            "nothing is verified for a release without a digest"
        );
        assert_eq!(updated.version, "v2.0.0");
        assert_eq!(updated.revision, "1@v2.0.0");
        assert_eq!(updated.update_source, app.update_source);
        let listed = appimage::list_integrated();
        assert_eq!(listed[0].revision, "1@v2.0.0", "the revision is persisted");
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn apply_update_keeps_the_desktop_file_id_and_install_path() {
        let guard = HomeGuard::new("stable-id");
        let root = guard.root.clone();

        let write_fixture = |path: &std::path::Path, name: &str| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                path,
                format!("#!/bin/sh\nmkdir -p squashfs-root\nprintf '[Desktop Entry]\\nType=Application\\nName={name}\\nExec=AppRun\\n' > squashfs-root/app.desktop\n"),
            )
            .unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        // Release assets usually keep one name across versions.
        let original = root.join("downloads/App-x86_64.AppImage");
        write_fixture(&original, "App 1");
        let installed = appimage::integrate(&original).unwrap();
        let entry = std::fs::read_to_string(&installed.desktop_path).unwrap();
        std::fs::write(
            &installed.desktop_path,
            entry.replace(
                "X-Caerus-UpdateSource=\n",
                "X-Caerus-UpdateSource=github:me/repo:App-*.AppImage\n",
            ),
        )
        .unwrap();
        let app = appimage::list_integrated().remove(0);

        let release = root.join("release/App-x86_64.AppImage");
        write_fixture(&release, "App 2");
        let url = format!("file://{}", release.display());
        let first = apply_update(&app, &self::release("v2", &url), &|_| {}).unwrap();
        let second = apply_update(&first, &self::release("v3", &url), &|_| {}).unwrap();

        for updated in [&first, &second] {
            assert_eq!(
                updated.desktop_path, app.desktop_path,
                "pinned launchers use this ID"
            );
            assert_eq!(updated.appimage_path, app.appimage_path);
        }
        assert_eq!(second.name, "App 2");
        assert_eq!(second.version, "v3");
        let listed = appimage::list_integrated();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].version, "v3");
        assert_eq!(listed[0].update_source, app.update_source);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn a_download_that_does_not_match_its_digest_is_not_installed() {
        let guard = HomeGuard::new("apply-digest");
        let root = guard.root.clone();
        let fixture = "#!/bin/sh\nmkdir -p squashfs-root\nprintf '[Desktop Entry]\\nType=Application\\nName=App\\nExec=AppRun\\n' > squashfs-root/app.desktop\n";
        let original = root.join("downloads/App.AppImage");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, fixture).unwrap();
        std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app = appimage::integrate(&original).unwrap();
        let before = std::fs::read(&app.appimage_path).unwrap();

        let new = root.join("release/App.AppImage");
        std::fs::create_dir_all(new.parent().unwrap()).unwrap();
        std::fs::write(&new, format!("{fixture}# v2\n")).unwrap();
        let url = format!("file://{}", new.display());

        let mut wrong = release("v2", &url);
        wrong.sha256 = Some("0".repeat(64));
        let error = apply_update(&app, &wrong, &|_| {}).unwrap_err();
        assert!(error.contains("SHA-256"), "{error}");
        assert_eq!(std::fs::read(&app.appimage_path).unwrap(), before);

        let mut right = release("v2", &url);
        right.sha256 = Some(sha256_file(&new).unwrap());
        assert_eq!(apply_update(&app, &right, &|_| {}).unwrap().version, "v2");
    }

    const UPDATE_FIXTURE: &str = "#!/bin/sh\nmkdir -p squashfs-root\nprintf '[Desktop Entry]\\nType=Application\\nName=App\\nExec=AppRun\\n' > squashfs-root/app.desktop\n";

    fn installed_update_fixture(root: &std::path::Path) -> AppImageApp {
        let original = root.join("downloads/App.AppImage");
        std::fs::create_dir_all(original.parent().unwrap()).unwrap();
        std::fs::write(&original, UPDATE_FIXTURE).unwrap();
        appimage::integrate(&original).unwrap()
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn declining_a_runtime_only_update_preserves_the_install_without_running_it() {
        let guard = HomeGuard::new("decline-runtime");
        let app = installed_update_fixture(&guard.root);
        let release_path = guard.root.join("update.AppImage");
        let marker = guard.root.join("runtime-started");
        std::fs::write(
            &release_path,
            format!("{UPDATE_FIXTURE}touch '{}'\n", marker.display()),
        )
        .unwrap();
        let mut release = release("v2", &format!("file://{}", release_path.display()));
        let before_binary = std::fs::read(&app.appimage_path).unwrap();
        let before_launcher = std::fs::read(&app.desktop_path).unwrap();
        let PreparedUpdate::NeedsRuntimeConsent(staged) =
            prepare_update(&app, &release, &|_| {}).unwrap()
        else {
            panic!("the runtime-only update must ask before installing");
        };
        assert!(staged.detail().contains("no published SHA-256"));
        let path = staged.path();
        assert!(path.is_file());
        drop(staged);
        assert!(!path.exists());
        assert!(!marker.exists());
        assert_eq!(std::fs::read(&app.appimage_path).unwrap(), before_binary);
        assert_eq!(std::fs::read(&app.desktop_path).unwrap(), before_launcher);

        release.sha256 = Some(sha256_file(&release_path).unwrap());
        let PreparedUpdate::NeedsRuntimeConsent(staged) =
            prepare_update(&app, &release, &|_| {}).unwrap()
        else {
            panic!("a verified digest does not replace runtime consent");
        };
        assert!(staged.detail().contains("matched"));
        assert!(!marker.exists());
        // Change the upstream asset after staging. Consent is for the bytes
        // already staged and verified, so it must run the original download.
        std::fs::write(&release_path, b"changed").unwrap();
        assert_eq!(staged.install_with_runtime_consent().unwrap().version, "v2");
        assert!(marker.is_file());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME and PATH; run with --ignored --test-threads=1"]
    fn an_update_cannot_resurrect_a_removed_or_readded_install() {
        for readd in [false, true] {
            let guard = HomeGuard::new("update-racing-removal");
            let app = installed_update_fixture(&guard.root);
            let download_started = guard.root.join("download-started");
            let removal_finished = guard.root.join("removal-finished");
            let replacement = guard.root.join("replacement.AppImage");
            let marker = guard.root.join("runtime-started");
            std::fs::write(
                &replacement,
                format!("{UPDATE_FIXTURE}touch '{}'\n", marker.display()),
            )
            .unwrap();
            let script = format!(
                r#"#!/bin/sh
set -eu
while [ "$1" != -o ]; do shift; done
touch '{}'
for i in 1 2 3 4 5; do
    if [ -e '{}' ]; then cp '{}' "$2"; exit; fi
    sleep 1
done
exit 1
"#,
                download_started.display(),
                removal_finished.display(),
                replacement.display(),
            );
            let _curl = PathGuard::with_fake_curl("download-race", &script);
            let result =
                prepare_update(&app, &release("v2", "https://example.test/update"), &|p| {
                    if matches!(p, UpdateProgress::Downloading { .. })
                        && download_started.exists()
                        && !removal_finished.exists()
                    {
                        appimage::remove(&app).unwrap();
                        if readd {
                            let added = installed_update_fixture(&guard.root);
                            assert_eq!(added.desktop_path, app.desktop_path);
                            assert_eq!(added.appimage_path, app.appimage_path);
                            assert!(appimage::remove(&app).is_err());
                        }
                        std::fs::write(&removal_finished, b"").unwrap();
                    }
                });
            assert!(matches!(result, Err(error) if error.contains("changed")));
            assert!(removal_finished.is_file());
            assert!(!marker.exists());
            assert_eq!(app.desktop_path.exists(), readd);
            assert_eq!(app.appimage_path.exists(), readd);
            if readd {
                assert_eq!(
                    std::fs::read_to_string(&app.appimage_path).unwrap(),
                    UPDATE_FIXTURE
                );
            }
        }
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn apply_update_leaves_the_old_install_intact_when_the_download_is_invalid() {
        let guard = HomeGuard::new("apply-update-invalid");
        let root = guard.root.clone();

        let original_path = root.join("downloads/Fixture.AppImage");
        std::fs::create_dir_all(original_path.parent().unwrap()).unwrap();
        std::fs::write(
            &original_path,
            "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    cat > squashfs-root/app.desktop <<'DESKTOP_EOF'\n[Desktop Entry]\nType=Application\nName=Fixture App\nExec=AppRun\nDESKTOP_EOF\n    ;;\n  *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&original_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app = appimage::integrate(&original_path).unwrap();

        // A "download" that is just garbage, not an AppImage at all —
        // extraction will fail.
        let bad_path = root.join("downloads/corrupt.AppImage");
        std::fs::write(&bad_path, b"not an appimage").unwrap();
        let download_url = format!("file://{}", bad_path.display());

        let result = apply_update(&app, &release("v2.0.0", &download_url), &|_| {});
        assert!(result.is_err(), "a corrupt download must not succeed");
        assert!(
            app.desktop_path.exists(),
            "the old desktop entry must survive a failed update"
        );
        assert!(
            app.appimage_path.exists(),
            "the old AppImage file must survive a failed update"
        );
    }
}
