// SPDX-License-Identifier: GPL-3.0-or-later
use super::github::{
    asset_sha256, compatible_assets, fetch_release, percent_encode, valid_github_tag,
};
use super::*;
use crate::backend::appimage_update_source::find_matching_asset;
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
        let root =
            std::env::temp_dir().join(format!("caerus-appimage-{tag}-test-{}", std::process::id()));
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
        let result = prepare_update(&app, &release("v2", "https://example.test/update"), &|p| {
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
