// SPDX-License-Identifier: GPL-3.0-or-later
//! Adding, replacing and changing an AppImage.
use super::extract::{extract, has_appimage_magic};
use super::extractor::extraction_runs_the_appimage;
use super::install::{
    allocate_id, install, operation_tag, safe_extension, write_new_file, writer_lock, InstallTarget,
};
use super::{
    applications_dir, extension_of, is_managed_binary, list_integrated, read_integrated,
    read_launcher, AppImageApp,
};
use crate::backend::appimage_elf::read_upd_info_from_path;
use crate::backend::appimage_launch::{self, LaunchOptions};
use crate::backend::appimage_update::picks_exactly;
use crate::backend::appimage_update_source::{
    embedded_info_to_source, format_update_source, parse_update_source, UpdateSource,
};
use std::path::Path;

/// Extracts `source_path`'s embedded desktop entry and icon, moves it into
/// `~/Applications` under a fresh id, and writes the generated `.desktop`
/// file. Fails cleanly (nothing moved, nothing written) if extraction
/// itself fails.
///
/// A symlinked `source_path` integrates a copy of the file it resolves to,
/// leaving both the link and its target alone: moving the link would carry
/// a relative target into `~/Applications`, where it dangles, and moving
/// the target would pull it out from under whatever else uses it (or fail
/// outright in a read-only folder). An AppImage that is already integrated,
/// directly or through a link, is refused rather than moved to a new id,
/// which would break the existing launcher.
#[cfg(test)]
pub fn integrate(source_path: &Path) -> Result<AppImageApp, String> {
    integrate_with_consent(source_path, true)
}

pub fn integrate_with_consent(
    source_path: &Path,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let _lock = writer_lock()?;
    let resolved = source_path
        .canonicalize()
        .map_err(|e| format!("could not open {}: {e}", source_path.display()))?;
    if !resolved.is_file() {
        return Err(format!("{} is not an AppImage file", source_path.display()));
    }
    if let Some(existing) = list_integrated()
        .into_iter()
        .find(|app| app.appimage_path.canonicalize().ok().as_ref() == Some(&resolved))
    {
        return Err(format!("{} is already integrated", existing.name));
    }
    let is_link = source_path
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_symlink());
    integrate_file(&resolved, is_link, allow_runtime)
}

fn integrate_file(
    source_path: &Path,
    keep_source: bool,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let update_source = update_source_for(source_path, "");
    integrate_as(
        source_path,
        keep_source,
        allow_runtime,
        &update_source,
        "",
        "",
    )
}

/// The update source to record for the AppImage at `path`: its embedded
/// update information when it has some, `fallback` otherwise. An empty
/// `.upd_info` section (appimagetool's own AppImage has one) is none.
pub(super) fn update_source_for(path: &Path, fallback: &str) -> String {
    read_upd_info_from_path(path)
        .filter(|raw| !raw.trim().is_empty())
        .map_or_else(
            || fallback.to_owned(),
            |raw| format_update_source(&embedded_info_to_source(&raw)),
        )
}

/// The update source to record for a download from `fallback`'s release
/// stream (an AppImageHub install) of release `tag`, whose assets are named
/// `release_assets`. The install records that tag as its version, so
/// embedded update information is only kept when it follows the same
/// stream: the same GitHub repository and tag, with a pattern that an
/// update check on `arch` would resolve to exactly the downloaded asset.
/// Anything else (a pinned older tag, another repository, a non-GitHub
/// transport, a generic pattern that also matches a sibling product) would
/// check a different release or fail, so `fallback` is kept instead.
pub(super) fn update_source_for_download(
    path: &Path,
    fallback: &str,
    asset_name: &str,
    release_assets: &[&str],
    tag: &str,
    arch: &str,
) -> String {
    let embedded = update_source_for(path, "");
    let same_stream = match (
        parse_update_source(&embedded),
        parse_update_source(fallback),
    ) {
        (
            UpdateSource::GitHub {
                owner,
                repo,
                tag: embedded_tag,
                asset_glob,
            },
            UpdateSource::GitHub {
                owner: fallback_owner,
                repo: fallback_repo,
                tag: fallback_tag,
                ..
            },
        ) => {
            owner.eq_ignore_ascii_case(&fallback_owner)
                && repo.eq_ignore_ascii_case(&fallback_repo)
                && embedded_tag == fallback_tag
                && picks_exactly(&asset_glob, asset_name, release_assets, tag, arch)
        }
        _ => false,
    };
    if same_stream {
        embedded
    } else {
        fallback.to_owned()
    }
}

fn integrate_as(
    source_path: &Path,
    keep_source: bool,
    allow_runtime: bool,
    update_source: &str,
    version: &str,
    revision: &str,
) -> Result<AppImageApp, String> {
    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "AppImage path has no file name".to_string())?
        .to_string();
    let extracted = extract(source_path, allow_runtime)?;
    let extension = safe_extension(source_path);
    let id = allocate_id(&file_name, &extension);
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id: &id,
            update_source,
            version,
            revision,
            launch: &LaunchOptions::default(),
            keep_source,
            replacing: None,
        },
    )
}

/// Integrates a file Caerus downloaded itself (an AppImageHub install),
/// moving it into place. `version` and `revision` are the release tag and
/// asset revision it came from, as after an update.
pub fn integrate_download(
    path: &Path,
    fallback_source: &str,
    release_assets: &[&str],
    version: &str,
    revision: &str,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let _lock = writer_lock()?;
    let asset_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let update_source = update_source_for_download(
        path,
        fallback_source,
        asset_name,
        release_assets,
        version,
        std::env::consts::ARCH,
    );
    integrate_as(
        path,
        false,
        allow_runtime,
        &update_source,
        version,
        revision,
    )
}

pub(super) fn verify_current_install(app: &AppImageApp) -> Result<(), String> {
    if app.desktop_path.parent() != Some(applications_dir().as_path())
        || extension_of(&app.desktop_path) != "desktop"
    {
        return Err("the desktop entry is outside Caerus's applications directory".into());
    }
    read_integrated(&app.desktop_path)
        .filter(|current| current == app)
        .map(|_| ())
        .ok_or_else(|| {
            "the installed desktop entry or AppImage changed; reload and try again".into()
        })
}

fn check_replacement_target(app: &AppImageApp) -> Result<(), String> {
    verify_current_install(app)?;
    if !is_managed_binary(app) {
        return Err(format!(
            "{} is not a regular Caerus-managed AppImage; remove its launcher and add it again",
            app.appimage_path.display()
        ));
    }
    Ok(())
}

pub(crate) fn update_needs_runtime(app: &AppImageApp, source: &Path) -> Result<bool, String> {
    let _lock = writer_lock()?;
    check_replacement_target(app)?;
    if !has_appimage_magic(source) {
        return Err("the downloaded update is not an AppImage".into());
    }
    Ok(extraction_runs_the_appimage(source))
}

/// Replaces `app` in place with the AppImage at `source_path`, keeping its
/// id, configured update source and install location, and recording
/// `version` and `revision`. The new file is extracted and checked first; if that fails,
/// the installed app is untouched.
pub(crate) fn replace(
    app: &AppImageApp,
    source_path: &Path,
    version: &str,
    revision: &str,
    allow_runtime: bool,
) -> Result<AppImageApp, String> {
    let id = app
        .desktop_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| "the installed app has no desktop file name".to_string())?;
    {
        let _lock = writer_lock()?;
        check_replacement_target(app)?;
    }
    let extracted = extract(source_path, allow_runtime)?;
    let _lock = writer_lock()?;
    check_replacement_target(app)?;
    install(
        source_path,
        &extracted,
        &InstallTarget {
            id,
            update_source: &app.update_source,
            version,
            revision,
            launch: &app.launch,
            keep_source: false,
            replacing: Some(app),
        },
    )
}

/// Stores `options` in `app`'s desktop entry and rewrites every `Exec=` line
/// to match, through a staged file renamed into place under the writer lock.
/// Nothing is written if the entry no longer matches `app` or an `Exec=`
/// line does not launch the AppImage.
pub fn set_launch_options(
    app: &AppImageApp,
    options: &LaunchOptions,
) -> Result<AppImageApp, String> {
    let options = options.validated()?;
    let _lock = writer_lock()?;
    verify_current_install(app)?;
    let (contents, metadata) = read_launcher(&app.desktop_path)
        .ok_or_else(|| "the desktop entry could not be read".to_string())?;
    let appimage_path = app.appimage_path.to_string_lossy();
    let updated =
        appimage_launch::apply_to_entry(&contents, &appimage_path, &app.launch, &options)?;
    let staged = app.desktop_path.with_file_name(format!(
        "{}.{}.tmp",
        app.desktop_path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        operation_tag()
    ));
    let written = write_new_file(&staged, &updated, Some(metadata.permissions()))
        .and_then(|()| std::fs::rename(&staged, &app.desktop_path));
    if let Err(e) = written {
        // A left-over file only takes space.
        let _ = std::fs::remove_file(&staged);
        return Err(format!("could not write the desktop entry: {e}"));
    }
    read_integrated(&app.desktop_path)
        .ok_or_else(|| "the saved desktop entry could not be read back".to_string())
}
