// SPDX-License-Identifier: GPL-3.0-or-later
use super::extractor::{dir_allows_exec, supervise, which_tool};
use super::install::{operation_tag, safe_extension, sanitize_id, write_new_file};
use super::integrate::{update_source_for, update_source_for_download};
use super::scratch::{
    scratch_base_dir, scratch_base_from, sweep_runners_in, sweep_scratch_in, unique_scratch_dir_at,
};
use super::*;
use std::cell::RefCell;

#[test]
fn vendor_key_keeps_unicode_whitespace_at_the_edges() {
    let contents = "[Desktop Entry]\nX-A = x\u{a0}\nX-B=  y \t\n";
    assert_eq!(vendor_key(contents, "X-A").as_deref(), Some("x\u{a0}"));
    assert_eq!(vendor_key(contents, "X-B").as_deref(), Some("y"));
}

#[test]
fn an_extraction_that_never_ends_is_stopped() {
    let started = std::time::Instant::now();
    let dir = unique_scratch_dir_at(&std::env::temp_dir(), "caerus-appimage-test-stop").unwrap();
    let pid_file = dir.join("pid");
    let mut command = Command::new("sh");
    command
        .args(["-c", "echo $$ >\"$1\"; exec sleep 60", "sh"])
        .arg(&pid_file);
    let limit = std::time::Duration::from_millis(500);
    let err = supervise(command, Path::new("/a/App.AppImage"), limit).unwrap_err();
    assert!(err.contains("did not finish extracting"), "{err}");
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    assert!(
        !Path::new("/proc").join(pid.trim()).exists(),
        "the process must be gone"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn noexec_mounts_are_detected_from_mountinfo() {
    let proc_noexec = std::fs::read_to_string("/proc/self/mountinfo")
        .ok()
        .and_then(|m| {
            m.lines()
                .find(|l| l.split_whitespace().nth(4) == Some("/proc"))
                .map(|l| l.contains("noexec"))
        });
    if let Some(noexec) = proc_noexec {
        assert_eq!(!dir_allows_exec(Path::new("/proc")), noexec);
    }
    assert!(dir_allows_exec(Path::new("/nonexistent-caerus-dir")));
}
use std::os::unix::fs::PermissionsExt;

#[test]
fn only_files_with_the_appimage_magic_are_run() {
    let dir = std::env::temp_dir().join(format!("caerus-magic-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, bytes: &[u8]| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    };
    let mut appimage = b"\x7fELF\x02\x01\x01\x00AI\x02".to_vec();
    appimage.resize(64, 0);
    assert!(has_appimage_magic(&file("type2", &appimage)));
    appimage[10] = 1;
    assert!(has_appimage_magic(&file("type1", &appimage)));
    let mut plain_elf = b"\x7fELF\x02\x01\x01\x00\x00\x00\x00".to_vec();
    plain_elf.resize(64, 0);
    assert!(
        !has_appimage_magic(&file("elf", &plain_elf)),
        "an ordinary program"
    );
    let mut legacy = plain_elf.clone();
    legacy.resize(32769 + 5, 0);
    legacy[32769..].copy_from_slice(b"CD001");
    assert!(
        has_appimage_magic(&file("legacy", &legacy)),
        "a type-1 AppImage from before the magic"
    );
    assert!(!has_appimage_magic(&file("short", b"\x7fELF")));
    assert!(!has_appimage_magic(&dir.join("missing")));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn installed_names_never_carry_odd_extensions_or_empty_ids() {
    assert_eq!(safe_extension(Path::new("/d/App.AppImage")), "AppImage");
    assert_eq!(safe_extension(Path::new("/d/App.appimage")), "appimage");
    assert_eq!(safe_extension(Path::new("/d/App.App$(x)Image")), "AppImage");
    assert_eq!(safe_extension(Path::new("/d/App")), "AppImage");
    assert_eq!(sanitize_id("★★★"), "");
}

#[test]
fn the_sweep_removes_only_scratch_of_dead_processes() {
    let base = unique_scratch_dir_at(&std::env::temp_dir(), "caerus-test-sweep").unwrap();
    let _guard = ScratchGuard(base.clone());
    // Above the kernel's highest process id.
    let dead = 4_194_305;
    let live = std::process::id();
    let gone = [
        format!("caerus-appimage-hub-{dead}-0-a"),
        format!("caerus-appimage-update-{dead}-0-a"),
        format!("caerus-appimage-extract-{dead}-0-a"),
    ];
    let kept = [
        format!("caerus-appimage-hub-{live}-0-a"),
        "appimagehub-icons".to_string(),
        format!("other-{dead}-0-a"),
    ];
    for name in gone.iter().chain(&kept) {
        std::fs::create_dir(base.join(name)).unwrap();
        std::fs::write(base.join(name).join("file"), "x").unwrap();
    }
    let part = base.join(format!(".appimagehub-feed.json.part-{dead}-0"));
    // The name older versions used.
    let old_part = base.join(format!(".appimagehub-feed.json.part-{dead}"));
    std::fs::write(&part, "x").unwrap();
    std::fs::write(&old_part, "x").unwrap();
    std::fs::write(base.join("appimagehub-feed.json"), "x").unwrap();

    sweep_scratch_in(&base);

    assert!(gone.iter().all(|name| !base.join(name).exists()));
    assert!(!part.exists() && !old_part.exists());
    assert!(kept
        .iter()
        .all(|name| base.join(name).join("file").exists()));
    assert!(base.join("appimagehub-feed.json").exists());
}

#[test]
fn the_sweep_of_shared_folders_takes_only_our_abandoned_runners() {
    let base = unique_scratch_dir_at(&std::env::temp_dir(), "caerus-test-runners").unwrap();
    let _guard = ScratchGuard(base.clone());
    let user = crate::backend::user::effective_id().unwrap();
    // Above the kernel's highest process id.
    let dead = 4_194_305;
    let abandoned = base.join(format!("caerus-runner-{dead}-0"));
    let kept = [
        format!("caerus-runner-{}-0", std::process::id()),
        format!("caerus-runner-{dead}"),
        format!("caerus-runner-{dead}-notes"),
        format!("caerus-appimage-extract-{dead}-0-a"),
        format!("other-{dead}-0"),
    ];
    for name in &kept {
        std::fs::create_dir(base.join(name)).unwrap();
    }
    std::fs::create_dir(&abandoned).unwrap();
    std::fs::write(abandoned.join("runner.AppImage"), "x").unwrap();
    let link = base.join(format!("caerus-runner-{dead}-1"));
    std::os::unix::fs::symlink(base.join(&kept[4]), &link).unwrap();

    sweep_runners_in(&base, user + 1);
    assert!(abandoned.exists(), "a folder of another user stays");
    sweep_runners_in(&base, user);
    assert!(!abandoned.exists());
    assert!(kept.iter().all(|name| base.join(name).exists()));
    assert!(link.is_symlink());
}

#[test]
fn scratch_dir_is_unique_exclusive_and_private() {
    let base = std::env::temp_dir();
    let first = unique_scratch_dir_at(&base, "caerus-appimage-test-scratch").unwrap();
    let second = unique_scratch_dir_at(&base, "caerus-appimage-test-scratch").unwrap();
    assert_ne!(first, second, "two allocations must never collide");
    for dir in [&first, &second] {
        let mode = std::fs::metadata(dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o700,
            "scratch dir must not be group/world accessible"
        );
    }
    let _ = std::fs::remove_dir_all(&first);
    let _ = std::fs::remove_dir_all(&second);
}

#[test]
fn launch_entry_refuses_a_replaced_launcher() {
    let scratch = ScratchGuard(
        unique_scratch_dir_at(&std::env::temp_dir(), "caerus-appimage-test-launch").unwrap(),
    );
    let desktop_path = scratch.0.join("app.desktop");
    let entry = "[Desktop Entry]\nType=Application\nName=Sample\nExec=/bin/true\n";
    std::fs::write(&desktop_path, entry).unwrap();
    let app = AppImageApp {
        identity: InstallIdentity {
            desktop: FileIdentity::at(&desktop_path),
            binary: None,
        },
        desktop_path,
        name: "Sample".into(),
        ..Default::default()
    };
    assert_eq!(app.launch_entry().unwrap(), entry);

    let replacement = scratch.0.join("replacement.desktop");
    std::fs::write(&replacement, entry).unwrap();
    std::fs::rename(replacement, &app.desktop_path).unwrap();
    assert!(app.launch_entry().unwrap_err().contains("changed on disk"));
}

#[test]
fn scratch_space_is_disk_backed_not_the_runtime_tmpfs() {
    assert_eq!(
        scratch_base_from(Some("/c".into()), Some("/h".into())),
        PathBuf::from("/c/caerus")
    );
    assert_eq!(
        scratch_base_from(None, Some("/h".into())),
        PathBuf::from("/h/.cache/caerus")
    );
    assert_eq!(scratch_base_from(None, None), std::env::temp_dir());
    for ignored in ["", "cache"] {
        assert_eq!(
            scratch_base_from(Some(ignored.into()), Some("/h".into())),
            PathBuf::from("/h/.cache/caerus"),
            "a relative XDG_CACHE_HOME ({ignored:?}) must be ignored"
        );
    }
}

fn removal_fixture(tag: &str) -> (PathBuf, AppImageApp) {
    let root = std::env::temp_dir().join(format!(
        "caerus-appimage-remove-order-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let app = AppImageApp {
        desktop_path: root.join("app.desktop"),
        appimage_path: root.join("app.AppImage"),
        icon_path: Some(root.join("app.png")),
        ..AppImageApp::default()
    };
    for path in [&app.desktop_path, &app.appimage_path] {
        std::fs::write(path, b"x").unwrap();
    }
    std::fs::write(app.icon_path.as_ref().unwrap(), b"x").unwrap();
    (root, app)
}

#[test]
fn failing_to_trash_the_appimage_keeps_its_desktop_entry_for_a_retry() {
    let (root, app) = removal_fixture("fail");
    let appimage = app.appimage_path.clone();
    let result = remove_with(&app, |path| {
        if path == appimage {
            Err("trash refused".into())
        } else {
            std::fs::remove_file(path).map_err(|e| e.to_string())
        }
    });
    assert!(result.is_err());
    assert!(
        app.desktop_path.exists(),
        "the entry that lists the app must survive so removal can be retried"
    );
    assert!(app.icon_path.as_ref().unwrap().exists());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failing_to_trash_the_entry_or_icon_is_reported() {
    for (tag, failing) in [("entry", "app.desktop"), ("icon", "app.png")] {
        let (root, app) = removal_fixture(tag);
        let error = remove_with(&app, |path| {
            if path.ends_with(failing) {
                Err(format!("could not move {} to the trash", path.display()))
            } else {
                std::fs::remove_file(path).map_err(|e| e.to_string())
            }
        })
        .unwrap_err();
        assert!(error.contains(failing), "{error}");
        assert!(app.desktop_path.exists());
        remove_with(&app, |path| {
            if path.exists() {
                std::fs::remove_file(path).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .unwrap();
        assert!(!app.desktop_path.exists());
        assert!(!app.icon_path.as_ref().unwrap().exists());
        let _ = std::fs::remove_dir_all(root);
    }
}

#[test]
fn removal_trashes_the_appimage_before_its_entry_and_icon() {
    let (root, app) = removal_fixture("order");
    let order = RefCell::new(Vec::new());
    remove_with(&app, |path| {
        order.borrow_mut().push(path.to_path_buf());
        std::fs::remove_file(path).map_err(|e| e.to_string())
    })
    .unwrap();
    assert_eq!(
        order.into_inner(),
        [
            app.appimage_path.clone(),
            app.icon_path.clone().unwrap(),
            app.desktop_path.clone()
        ]
    );
    let _ = std::fs::remove_dir_all(root);
}

pub(crate) struct TestEnv {
    root: PathBuf,
    prev_home: Option<std::ffi::OsString>,
    prev_xdg: Option<std::ffi::OsString>,
    prev_cache: Option<std::ffi::OsString>,
}

impl TestEnv {
    pub(crate) fn new(tag: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("caerus-appimage-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_xdg = std::env::var_os("XDG_DATA_HOME");
        let prev_cache = std::env::var_os("XDG_CACHE_HOME");
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
        std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));
        Self {
            root,
            prev_home,
            prev_xdg,
            prev_cache,
        }
    }

    fn source_dir(&self) -> PathBuf {
        self.root.join("downloads")
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        for (key, value) in [
            ("HOME", self.prev_home.take()),
            ("XDG_DATA_HOME", self.prev_xdg.take()),
            ("XDG_CACHE_HOME", self.prev_cache.take()),
        ] {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

pub(crate) fn write_fixture_appimage(path: &Path, desktop_body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    cat > squashfs-root/app.desktop <<'DESKTOP_EOF'\n{desktop_body}\nDESKTOP_EOF\n    printf 'PNGFAKE' > squashfs-root/icon.png\n    ;;\n  *) exit 1 ;;\nesac\n"
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

pub(crate) const DESKTOP_WITH_ICON: &str =
    "[Desktop Entry]\nType=Application\nName=Fixture App\nIcon=icon\nExec=AppRun\n";
const DESKTOP_WITHOUT_ICON: &str =
    "[Desktop Entry]\nType=Application\nName=Fixture App\nExec=AppRun\n";

/// An ELF header stub (section table ends at byte 64) followed by a real
/// squashfs image, so the metadata is readable without running anything.
/// `None` when `mksquashfs` is not installed.
fn write_static_appimage(path: &Path, scratch: &Path) -> Option<()> {
    which_tool("mksquashfs")?;
    let root = scratch.join("image-root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("app.desktop"), DESKTOP_WITH_ICON).unwrap();
    std::fs::write(root.join("icon.png"), b"PNGSTATIC").unwrap();
    let image = scratch.join("image.squashfs");
    let _ = std::fs::remove_file(&image);
    let status = Command::new("mksquashfs")
        .arg(&root)
        .arg(&image)
        .args(["-noappend", "-quiet", "-no-progress"])
        .status()
        .ok()?;
    status.success().then_some(())?;
    let mut header = vec![0u8; 64];
    header[..4].copy_from_slice(b"\x7fELF");
    header[4] = 2; // 64-bit
    header[5] = 1; // little endian
    header[8..10].copy_from_slice(b"AI");
    header[10] = 2;
    header[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff
    header[58..60].copy_from_slice(&64u16.to_le_bytes()); // e_shentsize
    header[60..62].copy_from_slice(&0u16.to_le_bytes()); // e_shnum
    let mut bytes = header;
    bytes.extend(std::fs::read(&image).unwrap());
    std::fs::write(path, bytes).unwrap();
    // Not executable: if anything tried to run it, it would fail loudly.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
    Some(())
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn a_squashfs_appimage_is_read_without_running_it_or_changing_its_mode() {
    let env = TestEnv::new("static-read");
    let path = env.source_dir().join("Static.AppImage");
    if write_static_appimage(&path, &env.source_dir()).is_none()
        || which_tool("unsquashfs").is_none()
    {
        return; // squashfs-tools is not installed here
    }
    assert!(!extraction_runs_the_appimage(&path));
    let app = integrate(&path).expect("read straight from the image");
    assert_eq!(app.name, "Fixture App");
    assert_eq!(
        std::fs::read(app.icon_path.as_ref().unwrap()).unwrap(),
        b"PNGSTATIC"
    );
    // The installed copy is executable even though the download was 0644.
    let mode = std::fs::metadata(&app.appimage_path)
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o111, 0o111);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn integrate_download_records_the_fallback_source_and_version() {
    let env = TestEnv::new("integrate-download");
    let path = env.source_dir().join("App-1.0.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate_download(
        &path,
        "github:me/app@latest:App-*.AppImage",
        &["App-1.0.AppImage"],
        "v1.0",
        "7@x",
        true,
    )
    .unwrap();
    assert_eq!(app.update_source, "github:me/app@latest:App-*.AppImage");
    assert_eq!(app.version, "v1.0");
    assert_eq!(app.revision, "7@x");
    assert_eq!(app.name, "Fixture App");
    assert!(
        !path.exists(),
        "the download is moved into place, not copied"
    );
    assert!(app.appimage_path.is_file());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn an_install_returns_what_its_launcher_stores() {
    let env = TestEnv::new("integrate-line-breaks");
    let path = env.source_dir().join("App-1.0.AppImage");
    write_fixture_appimage(
        &path,
        &DESKTOP_WITH_ICON.replace("Name=Fixture App", "Name=Fixture\rApp"),
    );
    let app = integrate_download(
        &path,
        "github:me/app@latest:App-*.AppImage\n",
        &["App-1.0.AppImage"],
        "v1.0\r\nx ",
        "7\n@x",
        true,
    )
    .unwrap();
    assert_eq!(app.name, "Fixture App");
    assert_eq!(app.version, "v1.0  x");
    assert_eq!(read_integrated(&app.desktop_path).as_ref(), Some(&app));
    super::integrate::verify_current_install(&app).unwrap();
}

#[test]
fn integrate_download_prefers_embedded_update_info() {
    let elf = crate::backend::appimage_elf::tests::build_test_elf64_le(&[(
        ".upd_info",
        b"gh-releases-zsync|a|b|latest|B-*.AppImage.zsync\0\0",
    )]);
    let path = std::env::temp_dir().join(format!(
        "caerus-appimage-embedded-{}.AppImage",
        std::process::id()
    ));
    std::fs::write(&path, elf).unwrap();
    assert_eq!(
        update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
        "github:a/b@latest:B-*.AppImage"
    );
    // An empty section (appimagetool ships one) is no update information.
    let empty =
        crate::backend::appimage_elf::tests::build_test_elf64_le(&[(".upd_info", b"\0\0\0\0")]);
    std::fs::write(&path, empty).unwrap();
    assert_eq!(
        update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
        "github:me/app@latest:App-*.AppImage"
    );
    assert_eq!(update_source_for(&path, ""), "");
    std::fs::write(&path, b"no ELF here").unwrap();
    assert_eq!(
        update_source_for(&path, "github:me/app@latest:App-*.AppImage"),
        "github:me/app@latest:App-*.AppImage"
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_download_keeps_embedded_info_only_on_the_same_release_stream() {
    let path = std::env::temp_dir().join(format!(
        "caerus-appimage-stream-{}.AppImage",
        std::process::id()
    ));
    let with_info = |info: &[u8]| {
        let elf = crate::backend::appimage_elf::tests::build_test_elf64_le(&[(".upd_info", info)]);
        std::fs::write(&path, elf).unwrap();
    };
    let fallback = "github:me/app@latest:App-*.AppImage";
    let asset = "App-2.0-x86_64.AppImage";
    let release = [asset, "App-2.0-aarch64.AppImage"];
    let keep =
        |path: &Path| update_source_for_download(path, fallback, asset, &release, "v2.0", "x86_64");
    // Same repository and tag, a pattern matching the download: kept.
    with_info(b"gh-releases-zsync|Me|App|latest|App-*-x86_64.AppImage.zsync\0");
    assert_eq!(keep(&path), "github:Me/App@latest:App-*-x86_64.AppImage");
    // A pinned older tag would offer v1.0 as an update to v2.0.
    with_info(b"gh-releases-zsync|me|app|v1.0|App-*.AppImage.zsync\0");
    assert_eq!(keep(&path), fallback);
    // Another repository, a pattern missing the download, or zsync.
    with_info(b"gh-releases-zsync|other|app|latest|App-*.AppImage.zsync\0");
    assert_eq!(keep(&path), fallback);
    with_info(b"gh-releases-zsync|me|app|latest|App-*-aarch64.AppImage.zsync\0");
    assert_eq!(keep(&path), fallback);
    with_info(b"zsync|https://example.com/App.AppImage.zsync\0");
    assert_eq!(keep(&path), fallback);
    // A generic pattern that also picks a sibling product's file.
    with_info(b"gh-releases-zsync|me|app|latest|*-x86_64.AppImage.zsync\0");
    let shared = [asset, "Other-2.0-x86_64.AppImage"];
    assert_eq!(
        update_source_for_download(&path, fallback, asset, &shared, "v2.0", "x86_64"),
        fallback
    );
    // The same generic pattern is kept when only this asset matches it.
    assert_eq!(keep(&path), "github:me/app@latest:*-x86_64.AppImage");
    let _ = std::fs::remove_file(&path);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn static_only_add_refuses_a_runtime_only_file() {
    let env = TestEnv::new("static-only");
    let path = env.source_dir().join("runtime.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);
    assert!(integrate_with_consent(&path, false).is_err());
    assert!(path.exists());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn integrating_a_relative_symlink_installs_a_copy_of_its_target() {
    let env = TestEnv::new("symlink");
    let real = env.source_dir().join("Real.AppImage");
    write_fixture_appimage(&real, DESKTOP_WITHOUT_ICON);
    let link = env.source_dir().join("Link.AppImage");
    std::os::unix::fs::symlink("Real.AppImage", &link).unwrap();
    let installed = integrate(&link).unwrap();
    let meta = installed.appimage_path.symlink_metadata().unwrap();
    assert!(
        meta.is_file(),
        "the installed AppImage must be a real file, not a link that dangles in ~/Applications"
    );
    assert!(real.is_file(), "the link's target is left where it is");
    assert!(link.is_file(), "the link still resolves");
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn an_already_integrated_appimage_is_refused_not_moved() {
    let env = TestEnv::new("reintegrate");
    let source = env.source_dir().join("App.AppImage");
    write_fixture_appimage(&source, DESKTOP_WITHOUT_ICON);
    let installed = integrate(&source).unwrap();
    let link = env.source_dir().join("Shortcut.AppImage");
    std::os::unix::fs::symlink(&installed.appimage_path, &link).unwrap();

    for again in [&installed.appimage_path, &link] {
        let error = integrate(again).unwrap_err();
        assert!(error.contains("already integrated"), "{error}");
    }
    assert!(installed.appimage_path.is_file());
    assert_eq!(list_integrated().len(), 1);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn scratch_dir_is_cleaned_up_when_destination_creation_fails() {
    let env = TestEnv::new("leak");
    let path = env.source_dir().join("Leaky.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    // Make `~/Applications` uncreatable: a plain file sits where the
    // directory needs to go, so `create_dir_all` fails.
    std::fs::write(home_applications_dir(), b"not a directory").unwrap();

    let before: Vec<_> = std::fs::read_dir(scratch_base_dir())
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("caerus-appimage-")
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();

    assert!(integrate(&path).is_err());

    let after: Vec<_> = std::fs::read_dir(scratch_base_dir())
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("caerus-appimage-")
                })
                .map(|e| e.path())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        before, after,
        "a failed integrate() must not leave its scratch directory behind"
    );
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn colliding_sanitized_ids_get_disambiguated() {
    let env = TestEnv::new("collide");
    let first_path = env.source_dir().join("My App.AppImage");
    let second_path = env.source_dir().join("my-app.AppImage");
    write_fixture_appimage(&first_path, DESKTOP_WITH_ICON);
    write_fixture_appimage(&second_path, DESKTOP_WITH_ICON);

    let first = integrate(&first_path).unwrap();
    let second = integrate(&second_path).unwrap();
    assert_ne!(first.desktop_path, second.desktop_path);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn same_file_name_from_different_sources_does_not_overwrite_the_first_install() {
    let env = TestEnv::new("dest-collide");
    let first_path = env.source_dir().join("dir-a/App.AppImage");
    let second_path = env.source_dir().join("dir-b/App.AppImage");
    write_fixture_appimage(&first_path, DESKTOP_WITH_ICON);
    write_fixture_appimage(&second_path, DESKTOP_WITH_ICON);

    let first = integrate(&first_path).unwrap();
    let second = integrate(&second_path).unwrap();
    assert_ne!(
        first.appimage_path, second.appimage_path,
        "two different AppImages that share a file name must not land on the same destination file"
    );
    assert!(
        first.appimage_path.exists(),
        "integrating the second AppImage must not overwrite the first one's installed file"
    );
    assert!(second.appimage_path.exists());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn integration_succeeds_without_an_icon() {
    let env = TestEnv::new("no-icon");
    let path = env.source_dir().join("NoIcon.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);

    let app = integrate(&path).unwrap();
    assert_eq!(app.icon_path, None);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn list_integrated_keeps_entries_whose_appimage_is_gone() {
    let env = TestEnv::new("stale");
    std::fs::create_dir_all(applications_dir()).unwrap();
    std::fs::write(
        applications_dir().join("stale.desktop"),
        "[Desktop Entry]\nType=Application\nName=Gone\nX-Caerus-AppImagePath=/does/not/exist.AppImage\nX-Caerus-UpdateSource=\nX-Caerus-Version=\n",
    )
    .unwrap();

    let listed = list_integrated();
    assert_eq!(listed.len(), 1, "a leftover launcher must stay removable");
    assert!(!listed[0].appimage_path.exists());
    remove(&listed[0]).unwrap();
    assert!(list_integrated().is_empty());
    drop(env);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn invalid_appimage_fails_cleanly_without_partial_state() {
    let env = TestEnv::new("invalid");
    let bogus = env.source_dir().join("not-an-appimage.AppImage");
    std::fs::create_dir_all(bogus.parent().unwrap()).unwrap();
    std::fs::write(&bogus, b"not an appimage at all").unwrap();
    std::fs::set_permissions(&bogus, std::fs::Permissions::from_mode(0o755)).unwrap();

    let before = list_integrated().len();
    assert!(integrate(&bogus).is_err());
    assert_eq!(list_integrated().len(), before);
    assert!(bogus.exists());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn remove_deletes_desktop_icon_and_appimage_file() {
    let env = TestEnv::new("remove");
    let path = env.source_dir().join("Removable.AppImage");
    write_script(
        &path,
        "mkdir -p squashfs-root\nprintf '[Desktop Entry]\nName=Fixture\nIcon=icon.xpm\nExec=AppRun\n' > squashfs-root/app.desktop\nprintf XPM > squashfs-root/icon.xpm",
    );

    let app = integrate(&path).unwrap();
    let icon = app.icon_path.as_ref().unwrap();
    assert_eq!(extension_of(icon), "xpm");
    assert_eq!(list_integrated(), std::slice::from_ref(&app));
    remove(&app).unwrap();
    assert!(!icon.exists());
    assert!(!app.desktop_path.exists());
    assert!(!app.appimage_path.exists());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn an_added_appimage_is_listed() {
    let env = TestEnv::new("store");
    let path = env.source_dir().join("Stored.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);

    assert!(list_integrated().is_empty());
    integrate(&path).unwrap();
    assert_eq!(list_integrated().len(), 1);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn failed_removal_keeps_the_row_so_it_can_be_retried() {
    let env = TestEnv::new("remove-partial-fail");
    let path = env.source_dir().join("Partial.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);

    integrate(&path).unwrap();
    assert_eq!(list_integrated().len(), 1);
    let app = list_integrated().remove(0);

    // Deny write on ~/Applications so the AppImage file itself cannot
    // be unlinked or trashed, forcing `remove()` to return Err.
    std::fs::set_permissions(
        home_applications_dir(),
        std::fs::Permissions::from_mode(0o555),
    )
    .unwrap();

    let result = remove(&app);
    std::fs::set_permissions(
        home_applications_dir(),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();

    if crate::backend::user::effective_id() == Some(0) {
        // Root bypasses the directory's write-permission check, so the
        // delete (or `gio trash`'s rename) succeeds anyway and the
        // injected failure this test relies on never happens — this CI
        // job's container runs as root. There's no portable way to make
        // a file undeletable by root without a capability this
        // container doesn't grant (e.g. CAP_LINUX_IMMUTABLE for
        // `chattr +i`), so the only thing left to check here is that the
        // list still reflects the removal.
        assert!(list_integrated().is_empty());
        return;
    }
    assert!(result.is_err(), "removal of the AppImage file must fail");
    assert_eq!(
        list_integrated().len(),
        1,
        "the desktop entry must survive so the row stays and removal can be retried"
    );
}

fn write_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn extraction_asks_only_for_the_desktop_entry_and_icon() {
    let env = TestEnv::new("patterns");
    let log = env.root.join("patterns.log");
    let path = env.source_dir().join("Big.AppImage");
    // Honors the pattern like the real runtime does: unpacks only what
    // it was asked for, and records every request.
    write_script(
        &path,
        &format!(
            "[ \"$1\" = --appimage-extract ] || exit 1\n\
             printf '%s\\n' \"$2\" >> '{log}'\n\
             mkdir -p squashfs-root/usr/share/icons\n\
             case \"$2\" in\n\
               '*.desktop') printf '{DESKTOP_WITH_ICON}' > squashfs-root/app.desktop ;;\n\
               'icon.*') ln -s usr/share/icons/real.png squashfs-root/icon.png ;;\n\
               usr/share/icons/real.png) printf PNG > squashfs-root/usr/share/icons/real.png ;;\n\
               *) exit 2 ;;\n\
             esac\n",
            log = log.display(),
        ),
    );

    let app = integrate(&path).unwrap();
    let requested = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        requested.lines().collect::<Vec<_>>(),
        ["*.desktop", "icon.*", "usr/share/icons/real.png"],
        "never unpack the whole image"
    );
    assert!(
        app.icon_path.is_some(),
        "an icon symlinked into usr/ must still be found"
    );
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn extraction_failure_reports_the_real_reason() {
    let env = TestEnv::new("extract-fail");
    let path = env.source_dir().join("Full.AppImage");
    write_script(&path, "echo 'write: No space left on device' >&2\nexit 3\n");
    let error = integrate(&path).unwrap_err();
    assert!(error.contains("No space left on device"), "{error}");
    assert!(error.contains('3'), "{error}");
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn replacing_keeps_the_installed_path_whatever_the_new_suffix() {
    let env = TestEnv::new("suffix");
    let path = env.source_dir().join("App.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate(&path).unwrap();

    let release = env.source_dir().join("release/app.appimage");
    write_fixture_appimage(&release, DESKTOP_WITH_ICON);
    let updated = replace(&app, &release, "v2", "", true).unwrap();
    assert_eq!(updated.appimage_path, app.appimage_path);
    assert!(updated.appimage_path.exists());
    let installed: Vec<_> = std::fs::read_dir(home_applications_dir())
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(installed.len(), 1, "{installed:?}");
}

#[test]
fn staging_files_never_follow_or_replace_an_existing_path() {
    let dir = std::env::temp_dir().join(format!("caerus-stage-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let victim = dir.join("victim");
    std::fs::write(&victim, "precious").unwrap();
    let planted = dir.join("app.desktop.tmp");
    std::os::unix::fs::symlink(&victim, &planted).unwrap();
    assert!(write_new_file(&planted, "clobbered", None).is_err());
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
    assert!(planted.symlink_metadata().unwrap().file_type().is_symlink());
    let fresh = dir.join("fresh");
    write_new_file(&fresh, "x", None).unwrap();
    assert!(write_new_file(&fresh, "y", None).is_err());
    assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "x");
    assert_ne!(operation_tag(), operation_tag());
    let _ = std::fs::remove_dir_all(&dir);
}

fn exec_lines(app: &AppImageApp) -> Vec<String> {
    std::fs::read_to_string(&app.desktop_path)
        .unwrap()
        .lines()
        .filter(|l| l.starts_with("Exec="))
        .map(String::from)
        .collect()
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn launch_options_are_saved_reloaded_and_survive_replace() {
    let env = TestEnv::new("launch-options");
    let path = env.source_dir().join("App.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate(&path).unwrap();
    assert_eq!(app.launch, LaunchOptions::default());
    assert!(!std::fs::read_to_string(&app.desktop_path)
        .unwrap()
        .contains("X-Caerus-Launch"));

    let options = LaunchOptions {
        args: "--ozone-platform=wayland \"two words\"".into(),
        env: vec![
            ("GDK_BACKEND".into(), "x11".into()),
            ("V".into(), "a b;c%".into()),
        ],
    };
    let saved = set_launch_options(&app, &options).unwrap();
    assert_eq!(saved.launch, options);
    assert_eq!(exec_lines(&saved).len(), 1);
    assert!(exec_lines(&saved)[0].starts_with("Exec=env \"GDK_BACKEND=x11\" \"V=a b;c%%\" \""));
    assert!(exec_lines(&saved)[0].ends_with(" \"--ozone-platform=wayland\" \"two words\" %U"));
    // A fresh read of the file gives the same app.
    assert_eq!(list_integrated(), vec![saved.clone()]);
    // The stale copy is refused.
    assert!(set_launch_options(&app, &LaunchOptions::default()).is_err());

    let release = env.source_dir().join("release/app.AppImage");
    write_fixture_appimage(&release, DESKTOP_WITH_ICON);
    let updated = replace(&saved, &release, "v2", "", true).unwrap();
    assert_eq!(updated.launch, options);
    assert_eq!(exec_lines(&updated), exec_lines(&saved));
    assert_eq!(list_integrated(), vec![updated.clone()]);

    let cleared = set_launch_options(&updated, &LaunchOptions::default()).unwrap();
    assert_eq!(cleared.launch, LaunchOptions::default());
    assert_eq!(exec_lines(&cleared).len(), 1);
    assert!(exec_lines(&cleared)[0].ends_with(" %U"));
    assert!(!exec_lines(&cleared)[0].contains("env"));
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn invalid_launch_options_change_nothing() {
    let env = TestEnv::new("launch-invalid");
    let path = env.source_dir().join("App.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate(&path).unwrap();
    let before = std::fs::read_to_string(&app.desktop_path).unwrap();
    for bad in [
        LaunchOptions {
            args: "a\nb".into(),
            env: vec![],
        },
        LaunchOptions {
            args: String::new(),
            env: vec![("1X".into(), "v".into())],
        },
        LaunchOptions {
            args: String::new(),
            env: vec![("X".into(), "v\r".into())],
        },
    ] {
        assert!(set_launch_options(&app, &bad).is_err());
    }
    assert_eq!(std::fs::read_to_string(&app.desktop_path).unwrap(), before);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn an_icon_that_cannot_be_put_in_place_is_not_named_by_the_entry() {
    let env = TestEnv::new("icon-blocked");
    let path = env.source_dir().join("Blocked.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    // A non-empty directory where the icon goes: renaming onto it fails.
    let blocker = icons_dir().join("blocked-appimage.png");
    std::fs::create_dir_all(blocker.join("x")).unwrap();

    let app = integrate(&path).unwrap();
    assert_eq!(app.icon_path, None);
    let entry = std::fs::read_to_string(&app.desktop_path).unwrap();
    assert!(!entry.contains("Icon="), "{entry}");
    let leftovers: Vec<_> = std::fs::read_dir(icons_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn a_nonregular_desktop_entry_refuses_replacement() {
    let env = TestEnv::new("rollback");
    let path = env.source_dir().join("Roll.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate(&path).unwrap();
    let old_binary = std::fs::read(&app.appimage_path).unwrap();
    let old_icon = std::fs::read(app.icon_path.as_ref().unwrap()).unwrap();

    // Swap the entry for a non-empty directory before replacement.
    std::fs::remove_file(&app.desktop_path).unwrap();
    std::fs::create_dir_all(app.desktop_path.join("x")).unwrap();

    let release = env.source_dir().join("release/Roll.AppImage");
    write_fixture_appimage(&release, DESKTOP_WITH_ICON);
    std::fs::write(
        &release,
        std::fs::read_to_string(&release)
            .unwrap()
            .replace("PNGFAKE", "PNGNEW"),
    )
    .unwrap();
    let error = replace(&app, &release, "v2", "", true).unwrap_err();
    assert!(error.contains("desktop entry"), "{error}");
    assert!(!error.contains("rollback also failed"), "{error}");
    assert_eq!(std::fs::read(&app.appimage_path).unwrap(), old_binary);
    assert_eq!(
        std::fs::read(app.icon_path.as_ref().unwrap()).unwrap(),
        old_icon
    );
    let stray: Vec<_> = std::fs::read_dir(home_applications_dir())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(stray.is_empty(), "{stray:?}");
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn a_stale_update_cannot_recreate_a_missing_appimage() {
    let env = TestEnv::new("rollback-missing");
    let path = env.source_dir().join("Gone.AppImage");
    write_fixture_appimage(&path, DESKTOP_WITH_ICON);
    let app = integrate(&path).unwrap();
    std::fs::remove_file(&app.appimage_path).unwrap();
    std::fs::remove_file(&app.desktop_path).unwrap();
    std::fs::create_dir_all(app.desktop_path.join("x")).unwrap();

    let release = env.source_dir().join("release/Gone.AppImage");
    write_fixture_appimage(&release, DESKTOP_WITH_ICON);
    assert!(replace(&app, &release, "v2", "", true).is_err());
    assert!(
        !app.appimage_path.exists(),
        "the update must not publish a binary the failed entry does not list"
    );
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn remove_refuses_to_trash_symlinks_or_similarly_named_files() {
    let env = TestEnv::new("remove-exact-filename");
    for (case, part) in [("symlink", ""), ("extra-suffix", ".other")] {
        let path = env.source_dir().join(format!("{case}.AppImage"));
        write_fixture_appimage(&path, DESKTOP_WITHOUT_ICON);
        let app = integrate(&path).unwrap();
        let kept = env.source_dir().join(format!("{case}-keep.AppImage"));
        std::fs::rename(&app.appimage_path, &kept).unwrap();
        if part.is_empty() {
            std::os::unix::fs::symlink(&kept, &app.appimage_path).unwrap();
        } else {
            let other = app.appimage_path.with_extension("other.AppImage");
            std::fs::copy(&kept, &other).unwrap();
            let desktop = std::fs::read_to_string(&app.desktop_path).unwrap();
            std::fs::write(
                &app.desktop_path,
                desktop.replace(
                    &format!("X-Caerus-AppImagePath={}", app.appimage_path.display()),
                    &format!("X-Caerus-AppImagePath={}", other.display()),
                ),
            )
            .unwrap();
        }
        let edited = list_integrated().remove(0);
        assert!(!is_managed_binary(&edited));
        remove(&edited).unwrap();
        assert!(edited.appimage_path.exists());
        assert!(kept.exists());
        assert!(!edited.desktop_path.exists());
    }
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME; run with --ignored --test-threads=1"]
fn a_root_desktop_entry_symlinked_into_usr_is_followed() {
    let env = TestEnv::new("desktop-link");
    let path = env.source_dir().join("Linked.AppImage");
    write_script(
        &path,
        &format!(
            "[ \"$1\" = --appimage-extract ] || exit 1\n\
             mkdir -p squashfs-root/usr/share/applications\n\
             case \"$2\" in\n\
               '*.desktop') ln -sf usr/share/applications/app.desktop squashfs-root/app.desktop ;;\n\
               usr/share/applications/app.desktop) printf '{DESKTOP_WITHOUT_ICON}' > squashfs-root/usr/share/applications/app.desktop ;;\n\
               *) exit 2 ;;\n\
             esac\n"
        ),
    );
    let app = integrate(&path).unwrap();
    assert_eq!(app.name, "Fixture App");
}
