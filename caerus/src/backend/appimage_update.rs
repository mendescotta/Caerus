//! GitHub-sourced update checking and applying. Per the design doc, only
//! GitHub-sourced updates can be auto-applied; other embedded sources are
//! reported as unsupported rather than faked.

use crate::backend::appimage::{self, AppImageApp};
use crate::backend::appimage_update_source::{
    find_matching_asset, parse_update_source, UpdateSource,
};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    UpToDate,
    Available {
        tag: String,
        download_url: String,
    },
    /// A release was found, but there's no recorded `current_version` to
    /// compare it against (the app was integrated, never updated through
    /// Caerus). Distinct from `UpToDate`: unlike that case, applying this
    /// release is exactly how the gap gets closed, so the UI must still
    /// offer Apply for it — treating this as `UpToDate` would mean a
    /// freshly integrated GitHub-sourced app can never update, since
    /// nothing else ever gives it a `version` to compare future checks
    /// against.
    VersionUnknown {
        tag: String,
        download_url: String,
    },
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
    pub fn release(&self) -> Option<(&str, &str)> {
        match self {
            UpdateCheck::Available { tag, download_url }
            | UpdateCheck::VersionUnknown { tag, download_url } => Some((tag, download_url)),
            UpdateCheck::UpToDate
            | UpdateCheck::UnsupportedSource
            | UpdateCheck::NoSource
            | UpdateCheck::CheckFailed(_) => None,
        }
    }
}

fn check_github(
    owner: &str,
    repo: &str,
    tag: &str,
    asset_glob: &str,
    current_version: &str,
) -> UpdateCheck {
    let path = if tag == "latest" {
        "releases/latest".to_string()
    } else {
        format!("releases/tags/{tag}")
    };
    let url = format!("https://api.github.com/repos/{owner}/{repo}/{path}");
    let output = match Command::new("curl")
        .args(["-fsSL", "--connect-timeout", "15", "--max-time", "30", &url])
        .output()
    {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return UpdateCheck::CheckFailed(format!(
                "GitHub API request failed (exit {:?})",
                output.status.code()
            ))
        }
        Err(e) => return UpdateCheck::CheckFailed(format!("could not run curl: {e}")),
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return UpdateCheck::CheckFailed("GitHub API returned invalid JSON".to_string());
    };
    let Some(tag_name) = value.get("tag_name").and_then(|v| v.as_str()) else {
        return UpdateCheck::CheckFailed("GitHub API response had no tag_name".to_string());
    };
    let assets: Vec<(String, String)> = value
        .get("assets")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    let name = a.get("name")?.as_str()?.to_string();
                    let url = a.get("browser_download_url")?.as_str()?.to_string();
                    Some((name, url))
                })
                .collect()
        })
        .unwrap_or_default();
    let Some((_, download_url)) = find_matching_asset(&assets, asset_glob) else {
        return UpdateCheck::CheckFailed(format!("no release asset matches pattern {asset_glob}"));
    };
    if current_version.is_empty() {
        // Happens right after `integrate()`, before any update has ever
        // been applied — there's no recorded version to compare against.
        // `apply_update` is the only thing that ever sets a concrete
        // version, so without this variant a freshly integrated app would
        // report `UpToDate` forever and never get a path to one.
        UpdateCheck::VersionUnknown {
            tag: tag_name.to_string(),
            download_url: download_url.clone(),
        }
    } else if tag_name == current_version {
        UpdateCheck::UpToDate
    } else {
        UpdateCheck::Available {
            tag: tag_name.to_string(),
            download_url: download_url.clone(),
        }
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
        } => check_github(&owner, &repo, &tag, &asset_glob, &app.version),
        UpdateSource::Embedded(_) => UpdateCheck::UnsupportedSource,
    }
}

/// Downloads `download_url` into disk-backed scratch space and replaces
/// `app` in place with it (`appimage::replace`). The download is extracted
/// and checked *before* the installed copy is touched, so a corrupt file or
/// a glob that matched the wrong asset fails here and leaves the working
/// install alone. The app keeps its desktop-file ID, install path and
/// configured `update_source`; `version` becomes `new_tag`. Only ever
/// called for a `GitHub`-sourced `Available` result; not re-checked here.
pub fn apply_update(
    app: &AppImageApp,
    download_url: &str,
    new_tag: &str,
) -> Result<AppImageApp, String> {
    let file_name = download_url
        .rsplit('/')
        .next()
        .and_then(|s| s.split('?').next())
        .filter(|s| !s.is_empty())
        .unwrap_or("update.AppImage")
        .to_string();

    let tmp_dir = appimage::unique_scratch_dir("caerus-appimage-update")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let _scratch = appimage::ScratchGuard(tmp_dir.clone());
    let tmp_path = tmp_dir.join(&file_name);

    let status = Command::new("curl")
        .args([
            "-fsSL",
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
        .arg(&tmp_path)
        .arg(download_url)
        .status();
    if !matches!(status, Ok(s) if s.success()) {
        return Err(format!("could not download the update from {download_url}"));
    }
    #[cfg(unix)]
    std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("could not make the downloaded file executable: {e}"))?;

    appimage::replace(app, &tmp_path, new_tag)
}

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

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
            std::env::set_var("PATH", &root);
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
            UpdateCheck::Available { tag, .. } => assert_eq!(tag, "v2.0.0"),
            other => panic!("expected Available, got {other:?}"),
        }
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
            UpdateCheck::VersionUnknown { tag, .. } => assert_eq!(tag, "v1.0.0"),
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
        let root = std::env::temp_dir().join(format!(
            "caerus-appimage-apply-update-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_xdg = std::env::var_os("XDG_DATA_HOME");
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));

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
        let mut app = appimage::integrate(&original_path).unwrap();
        app.update_source = "github:me/repo:Fixture-*.AppImage".to_string();

        let new_path = root.join("downloads/Fixture-2.AppImage");
        write_fixture(&new_path);
        let download_url = format!("file://{}", new_path.display());

        let updated = apply_update(&app, &download_url, "v2.0.0").unwrap();
        assert_eq!(updated.version, "v2.0.0");
        assert_eq!(updated.update_source, app.update_source);

        for (key, value) in [("HOME", prev_home), ("XDG_DATA_HOME", prev_xdg)] {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn apply_update_keeps_the_desktop_file_id_and_install_path() {
        let root = std::env::temp_dir().join(format!(
            "caerus-appimage-stable-id-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let saved: Vec<_> = ["HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
        std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));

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
        let mut app = appimage::integrate(&original).unwrap();
        app.update_source = "github:me/repo:App-*.AppImage".into();

        let release = root.join("release/App-x86_64.AppImage");
        write_fixture(&release, "App 2");
        let first = apply_update(&app, &format!("file://{}", release.display()), "v2").unwrap();
        let second = apply_update(&first, &format!("file://{}", release.display()), "v3").unwrap();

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

        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
    fn apply_update_leaves_the_old_install_intact_when_the_download_is_invalid() {
        let root = std::env::temp_dir().join(format!(
            "caerus-appimage-apply-update-invalid-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_xdg = std::env::var_os("XDG_DATA_HOME");
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));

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

        let result = apply_update(&app, &download_url, "v2.0.0");
        assert!(result.is_err(), "a corrupt download must not succeed");
        assert!(
            app.desktop_path.exists(),
            "the old desktop entry must survive a failed update"
        );
        assert!(
            app.appimage_path.exists(),
            "the old AppImage file must survive a failed update"
        );

        for (key, value) in [("HOME", prev_home), ("XDG_DATA_HOME", prev_xdg)] {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
