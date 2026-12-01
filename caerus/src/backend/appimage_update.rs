//! GitHub-sourced update checking and applying. Per the design doc, only
//! GitHub-sourced updates can be auto-applied; other embedded sources are
//! reported as unsupported rather than faked.

use crate::backend::appimage::{self, AppImageApp};
use crate::backend::appimage_desktop::{
    parse_desktop_entry, write_desktop_entry, DesktopEntryFields,
};
use crate::backend::appimage_update_source::{
    find_matching_asset, parse_update_source, UpdateSource,
};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheck {
    UpToDate,
    Available { tag: String, download_url: String },
    UnsupportedSource,
    CheckFailed(String),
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
    if tag_name == current_version || current_version.is_empty() {
        // An empty `current_version` only happens right after `integrate()`,
        // before any update has been applied — there's no recorded version
        // to compare against, so reporting `Available` would offer to
        // "update" a release that may already be the one just installed.
        // `apply_update` always sets a concrete tag, so this is a one-time,
        // not a permanent, gap. The request above still runs so a real
        // failure (network, API shape) is reported as `CheckFailed`, not
        // silently folded into this.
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
/// prior-seen ETag/Last-Modified to diff against. A network or parse
/// failure is always `CheckFailed`, never silently `UpToDate`.
pub fn check_update(app: &AppImageApp) -> UpdateCheck {
    match parse_update_source(&app.update_source) {
        UpdateSource::None => UpdateCheck::UpToDate,
        UpdateSource::GitHub {
            owner,
            repo,
            tag,
            asset_glob,
        } => check_github(&owner, &repo, &tag, &asset_glob, &app.version),
        UpdateSource::Embedded(_) => UpdateCheck::UnsupportedSource,
    }
}

/// Downloads `download_url` and integrates it fresh (so a changed
/// icon/name upstream is picked up) *before* touching the old
/// installation — a corrupt download or a glob that matched the wrong
/// asset must fail extraction here and leave the working install
/// untouched. Only once the new copy is confirmed good is the old
/// integration removed. Restores the app's originally configured
/// `update_source` and sets `version` to `new_tag` on the result — update
/// must never lose the configured source. Only ever called for a
/// `GitHub`-sourced `Available` result; not re-checked here.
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
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!("could not download the update from {download_url}"));
    }
    #[cfg(unix)]
    if let Err(e) = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o755)) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(format!(
            "could not make the downloaded file executable: {e}"
        ));
    }

    let integrate_result = appimage::integrate(&tmp_path);
    let _ = std::fs::remove_dir_all(&tmp_dir);
    let new_app = integrate_result?;

    let desktop_contents = std::fs::read_to_string(&new_app.desktop_path)
        .map_err(|e| format!("could not re-read the new desktop entry: {e}"))?;
    let parsed = parse_desktop_entry(&desktop_contents);
    let exec = parsed
        .exec
        .clone()
        .unwrap_or_else(|| format!("\"{}\" %U", new_app.appimage_path.display()));
    let appimage_path_str = new_app.appimage_path.to_string_lossy().into_owned();
    let out = write_desktop_entry(&DesktopEntryFields {
        name: &new_app.name,
        comment: parsed.comment.as_deref(),
        icon: parsed.icon.as_deref(),
        categories: parsed.categories.as_deref(),
        exec: &exec,
        appimage_path: &appimage_path_str,
        update_source: &app.update_source,
        version: new_tag,
    });
    std::fs::write(&new_app.desktop_path, out)
        .map_err(|e| format!("could not update the desktop entry: {e}"))?;

    // The new entry now has its final contents (configured update_source,
    // new_tag); only now remove the old install. A failure here must not
    // be reported as a failed update — the new copy is already in place
    // and listable — only as a cleanup problem.
    appimage::remove(app)
        .map_err(|e| format!("updated, but the old copy could not be removed: {e}"))?;

    Ok(AppImageApp {
        update_source: app.update_source.clone(),
        version: new_tag.to_string(),
        ..new_app
    })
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
    fn no_source_is_always_up_to_date() {
        let app = AppImageApp::default();
        assert_eq!(check_update(&app), UpdateCheck::UpToDate);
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
