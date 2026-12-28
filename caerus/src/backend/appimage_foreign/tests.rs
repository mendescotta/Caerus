// SPDX-License-Identifier: GPL-3.0-or-later
use super::launchers::{
    exec_program, handler_program, main_group_value, replace_program, repoint_handler,
    unescape_value,
};
use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "caerus-foreign-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Test builds accept a `#!` script as an AppImage.
fn appimage(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
}

#[test]
fn exec_lines_name_their_program_through_env_and_quotes() {
    assert_eq!(
        exec_program("env DESKTOPINTEGRATION=1 /home/u/AppImages/tiled.appimage %F").as_deref(),
        Some("/home/u/AppImages/tiled.appimage")
    );
    assert_eq!(
        exec_program(r#""/home/u/My Apps/App.AppImage" %U"#).as_deref(),
        Some("/home/u/My Apps/App.AppImage")
    );
    assert_eq!(
        exec_program("env -u X -- /a/b.AppImage").as_deref(),
        Some("/a/b.AppImage")
    );
    assert_eq!(exec_program("firefox %u").as_deref(), Some("firefox"));
    assert_eq!(unescape_value(r"/a\sb\\c"), r"/a b\c");
}

#[test]
fn the_main_group_wins_over_actions() {
    let entry = "[Desktop Action new]\nName=New Window\nExec=/x\n\
                 [Desktop Entry]\nName=Ladybird\nExec=/app\n";
    assert_eq!(main_group_value(entry, "Name").as_deref(), Some("Ladybird"));
    assert_eq!(main_group_value(entry, "Exec").as_deref(), Some("/app"));
}

#[test]
fn the_scan_finds_foreign_launchers_folders_and_links() {
    let root = temp_dir("scan");
    let applications = root.join("share/applications");
    let gear = root.join("AppImages");
    let home_apps = root.join("Applications");
    let bin = root.join("bin");
    let downloads = root.join("Downloads");
    for dir in [&applications, &bin, &downloads] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // Gear Lever: a launcher through env, an icon in .icons.
    appimage(&gear.join("tiled.appimage"));
    std::fs::create_dir_all(gear.join(".icons")).unwrap();
    std::fs::write(gear.join(".icons/tiled"), "png").unwrap();
    std::fs::write(
        applications.join("tiled.desktop"),
        format!(
            "[Desktop Entry]\nName=Tiled\nIcon={icons}/tiled\n\
             Exec=env DESKTOPINTEGRATION=1 {app} %F\n",
            icons = gear.join(".icons").display(),
            app = gear.join("tiled.appimage").display()
        ),
    )
    .unwrap();
    // A manual install: its own launcher, a link in bin, a default app.
    let ladybird = home_apps.join("ladybird-2026.48.1-Linux-x86_64.AppImage");
    appimage(&ladybird);
    std::fs::write(
        applications.join("org.ladybird.Ladybird.desktop"),
        format!(
            "[Desktop Entry]\nName=Ladybird\nIcon=org.ladybird.Ladybird\nExec={} %U\n",
            ladybird.display()
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink(&ladybird, bin.join("ladybird")).unwrap();
    // Its hidden sign-in handler stays and follows the file.
    std::fs::write(
        applications.join("ladybird-handler.desktop"),
        format!(
            "[Desktop Entry]\nName=Ladybird\nNoDisplay=true\n\
             MimeType=x-scheme-handler/lady\nExec=\"{}\" %u\n",
            ladybird.display()
        ),
    )
    .unwrap();
    let mimeapps = root.join("mimeapps.list");
    std::fs::write(
        &mimeapps,
        "[Default Applications]\nx-scheme-handler/https=org.ladybird.Ladybird.desktop;\n",
    )
    .unwrap();
    // A loose download, one Caerus manages, and things to skip.
    appimage(&downloads.join("OpenHuman_0.64.15_amd64.AppImage"));
    let managed = home_apps.join("vectorcraft.AppImage");
    appimage(&managed);
    std::fs::write(
        applications.join("vectorcraft.desktop"),
        format!(
            "[Desktop Entry]\nName=VectorCraft\nExec={0}\nX-Caerus-AppImagePath={0}\n",
            managed.display()
        ),
    )
    .unwrap();
    std::fs::write(downloads.join("notes.txt"), "not an AppImage").unwrap();
    // An AppImage in the home folder itself, found by its launchers,
    // whose icons are in theme folders below it: those stay.
    let loose_app = root.join("Loose.AppImage");
    appimage(&loose_app);
    let theme_icons = [
        root.join(".icons/loose.png"),
        root.join("share/icons/hicolor/256x256/apps/loose.png"),
        root.join("Pictures/loose.png"),
    ];
    for (n, icon) in theme_icons.iter().enumerate() {
        std::fs::create_dir_all(icon.parent().unwrap()).unwrap();
        std::fs::write(icon, "png").unwrap();
        std::fs::write(
            applications.join(format!("loose{n}.desktop")),
            format!(
                "[Desktop Entry]\nName=Loose\nIcon={}\nExec={}\n",
                icon.display(),
                loose_app.display()
            ),
        )
        .unwrap();
    }
    std::fs::write(
        applications.join("firefox.desktop"),
        "[Desktop Entry]\nName=Firefox\nExec=firefox %u\n",
    )
    .unwrap();

    let places = Places {
        destination: home_apps.clone(),
        applications,
        folders: vec![
            home_apps.clone(),
            gear.clone(),
            bin.clone(),
            downloads.clone(),
        ],
        mimeapps: vec![mimeapps],
        icon_themes: vec![root.join("share/icons"), root.join(".icons")],
    };
    let managed = vec![managed.canonicalize().unwrap()];
    let found = scan(&places, &managed).unwrap();
    let names: Vec<&str> = found.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(
        names,
        ["Ladybird", "Loose", "OpenHuman 0.64.15 amd64", "Tiled"]
    );

    let lady = &found[0];
    assert_eq!(lady.path, ladybird.canonicalize().unwrap());
    assert_eq!(lady.links, [bin.join("ladybird")]);
    assert!(lady.icon_files.is_empty(), "theme icons are left alone");
    assert!(lady.is_default_app);
    assert_eq!(
        lady.launchers,
        [places.applications.join("org.ladybird.Ladybird.desktop")]
    );
    assert_eq!(
        lady.handlers,
        [places.applications.join("ladybird-handler.desktop")]
    );
    let in_home = &found[1];
    assert_eq!(in_home.launchers.len(), 3);
    assert!(
        in_home.icon_files.is_empty(),
        "theme icons and other folders' icons are left alone"
    );
    let tiled = &found[3];
    assert_eq!(tiled.launchers, [places.applications.join("tiled.desktop")]);
    assert_eq!(
        tiled.icon_files,
        [gear.join(".icons/tiled").canonicalize().unwrap()]
    );
    assert!(!tiled.is_default_app);
    let loose = &found[2];
    assert!(loose.launchers.is_empty() && loose.links.is_empty());
    assert!(lady.in_destination && !loose.in_destination && !tiled.in_destination);
    assert_eq!(loose.plan().len(), 1);

    // A file replaced at the same path is not the one listed.
    let again = scan(&places, &managed).unwrap();
    assert!(again[0].same_files(lady) && again[3].same_files(tiled));
    let launcher = places.applications.join("tiled.desktop");
    let text = std::fs::read_to_string(&launcher).unwrap();
    std::fs::remove_file(&launcher).unwrap();
    std::fs::write(&launcher, text).unwrap();
    let replaced = scan(&places, &managed).unwrap();
    assert_eq!(replaced[3].launchers, tiled.launchers);
    assert!(!replaced[3].same_files(tiled));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME and uses gio trash; run with --ignored --test-threads=1"]
fn adopt_takes_over_a_gear_lever_install() {
    use crate::backend::appimage::tests::{write_fixture_appimage, TestEnv, DESKTOP_WITH_ICON};
    let _env = TestEnv::new("adopt");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let applications = home.join(".local/share/applications");
    std::fs::create_dir_all(&applications).unwrap();
    let app = home.join("AppImages/fixture.appimage");
    write_fixture_appimage(&app, DESKTOP_WITH_ICON);
    std::fs::create_dir_all(home.join("AppImages/.icons")).unwrap();
    let icon = home.join("AppImages/.icons/fixture");
    std::fs::write(&icon, "png").unwrap();
    let launcher = applications.join("fixture.desktop");
    std::fs::write(
        &launcher,
        format!(
            "[Desktop Entry]\nName=Fixture\nIcon={}\nExec=env DESKTOPINTEGRATION=1 {} %F\n",
            icon.display(),
            app.display()
        ),
    )
    .unwrap();
    let handler = applications.join("fixture-handler.desktop");
    std::fs::write(
        &handler,
        format!(
            "[Desktop Entry]\nName=Fixture\nNoDisplay=true\nExec=\"{}\" %u\n",
            app.display()
        ),
    )
    .unwrap();
    std::fs::create_dir_all(home.join(".local/bin")).unwrap();
    let link = home.join(".local/bin/fixture");
    std::os::unix::fs::symlink(&app, &link).unwrap();

    let found = scan_user().unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    let adopted = adopt(&found[0], true).unwrap();
    assert!(adopted.warnings.is_empty(), "{:?}", adopted.warnings);
    let new = adopted.app.appimage_path.clone();
    assert!(new.starts_with(home.join("Applications")));
    assert!(!app.exists(), "the AppImage was moved");
    assert!(
        !launcher.exists() && !icon.exists(),
        "old launcher and icon trashed"
    );
    assert_eq!(std::fs::read_link(&link).unwrap(), new);
    let handler_text = std::fs::read_to_string(&handler).unwrap();
    assert!(handler_text.contains(&new.display().to_string()));
    assert!(scan_user().unwrap().is_empty(), "nothing is left unmanaged");
    assert_eq!(list_integrated().len(), 1);
}

#[test]
fn a_hidden_handler_is_pointed_at_the_new_file() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir("handler");
    let old = root.join("old.AppImage");
    let new = root.join("Applications/new.AppImage");
    appimage(&old);
    appimage(&new);
    let handler = root.join("app-handler.desktop");
    std::fs::write(
        &handler,
        format!(
            "[Desktop Entry]\nName=App\nNoDisplay=true\n\
             MimeType=x-scheme-handler/app\nExec=\"{}\" %u\n",
            old.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&handler, std::fs::Permissions::from_mode(0o750)).unwrap();
    let old_real = old.canonicalize().unwrap();
    let program = handler_program(&handler, &old_real).unwrap();
    repoint_handler(&handler, &program, &new).unwrap();
    let mode = std::fs::metadata(&handler).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o750, "the handler keeps its permissions");
    let text = std::fs::read_to_string(&handler).unwrap();
    assert!(text.contains(&format!("Exec=\"{}\" %u", new.display())));
    assert!(text.contains("MimeType=x-scheme-handler/app"));
    // It no longer starts the old file: left alone.
    assert!(handler_program(&handler, &old_real).is_err());
    assert!(repoint_handler(&handler, &program, &new).is_err());

    // Started through a link the scan does not see: the link is read
    // before the move, and the handler still follows the file.
    let alias = root.join("bin/app");
    std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&old, &alias).unwrap();
    std::fs::write(
        &handler,
        format!(
            "[Desktop Entry]\nNoDisplay=true\nExec=\"{}\" %u\n",
            alias.display()
        ),
    )
    .unwrap();
    let program = handler_program(&handler, &old_real).unwrap();
    std::fs::rename(&old, root.join("moved.AppImage")).unwrap();
    repoint_handler(&handler, &program, &new).unwrap();
    let text = std::fs::read_to_string(&handler).unwrap();
    assert!(text.contains(&format!("Exec=\"{}\" %u", new.display())));

    // Only the program changes: arguments and assignments that contain
    // the same text keep it.
    std::fs::rename(root.join("moved.AppImage"), &old).unwrap();
    let alias = alias.display();
    std::fs::write(
        &handler,
        format!(
            "[Desktop Entry]\nNoDisplay=true\nTryExec={alias}\n\
             Exec=env APP_HOME={alias}-data \"{alias}\" --user-data-dir={alias}-profile {alias} %u\n"
        ),
    )
    .unwrap();
    let program = handler_program(&handler, &old_real).unwrap();
    std::fs::rename(&old, root.join("moved.AppImage")).unwrap();
    repoint_handler(&handler, &program, &new).unwrap();
    let text = std::fs::read_to_string(&handler).unwrap();
    let new = new.display();
    assert!(text.contains(&format!("TryExec={new}\n")), "{text}");
    assert!(
        text.contains(&format!(
            "Exec=env APP_HOME={alias}-data \"{new}\" --user-data-dir={alias}-profile {alias} %u\n"
        )),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_the_whole_program_argument_is_replaced() {
    assert_eq!(
        replace_program(r#" "/a/app" --dir="/a/app" %u"#, "/a/app", "/b/new").as_deref(),
        Some(r#" "/b/new" --dir="/a/app" %u"#)
    );
    assert_eq!(
        replace_program("/a/app-x /a/app", "/a/app", "/b/new").as_deref(),
        Some("/a/app-x /b/new")
    );
    assert_eq!(replace_program("/a/apps %u", "/a/app", "/b/new"), None);
}

#[test]
fn a_folder_that_cannot_be_read_fails_the_scan() {
    let root = temp_dir("unreadable");
    let places = |applications: PathBuf| Places {
        destination: root.join("Applications"),
        applications,
        folders: vec![root.join("missing")],
        mimeapps: Vec::new(),
        icon_themes: Vec::new(),
    };
    // Missing folders are empty.
    assert_eq!(scan(&places(root.join("nothing")), &[]), Ok(Vec::new()));
    // One that exists but cannot be listed (here a file, so this
    // holds as root too) is an error, not an empty list.
    let not_a_dir = root.join("applications");
    std::fs::write(&not_a_dir, "").unwrap();
    let err = scan(&places(not_a_dir), &[]).unwrap_err();
    assert!(err.contains("could not read"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_link_is_repointed_only_while_it_still_points_at_the_old_file() {
    let root = temp_dir("repoint");
    let old = root.join("old.AppImage");
    let new = root.join("new.AppImage");
    appimage(&old);
    appimage(&new);
    let link = root.join("app");
    std::os::unix::fs::symlink(&old, &link).unwrap();
    repoint_link(&link, &old, &new).unwrap();
    assert_eq!(std::fs::read_link(&link).unwrap(), new);
    // Now it points elsewhere: left alone.
    assert!(repoint_link(&link, &old, &root.join("third")).is_err());
    assert_eq!(std::fs::read_link(&link).unwrap(), new);
    let _ = std::fs::remove_dir_all(&root);
}
