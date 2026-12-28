// SPDX-License-Identifier: GPL-3.0-or-later
//! Releases on GitHub: asking for one and choosing its file.
use super::{Release, UpdateCheck};
use crate::backend::appimage_update_source::find_matching_asset;
use std::process::Command;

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

pub(super) fn check_github(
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
pub(super) fn asset_sha256(asset: &serde_json::Value) -> Result<Option<String>, String> {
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
pub(super) fn valid_github_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 255
        && tag != "."
        && tag != ".."
        && !tag.chars().any(char::is_control)
}

/// `value` as one URL path segment: everything but unreserved characters
/// is percent-encoded, `/` included.
pub(super) fn percent_encode(value: &str) -> String {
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
