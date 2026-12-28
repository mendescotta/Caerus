// SPDX-License-Identifier: GPL-3.0-or-later
use super::apps::{developer, store_apps, StoreApp};
use super::status::chip;
use super::*;
use crate::ui::appimage::Progress;

fn hub(repo: &str) -> HubApp {
    HubApp {
        name: "App".into(),
        description: String::new(),
        categories: Vec::new(),
        author: None,
        license: None,
        icon: None,
        github: ("me".into(), repo.into()),
    }
}

#[test]
fn cards_name_the_author_or_the_categories_or_the_repository() {
    let mut app = hub("app");
    assert_eq!(developer(&app), "me/app");
    app.categories = vec!["Graphics".into(), "Utility".into()];
    assert_eq!(developer(&app), "Graphics, Utility");
    app.author = Some("Ada".into());
    assert_eq!(developer(&app), "Ada");
}

fn installed(name: &str, source: &str) -> AppImageApp {
    AppImageApp {
        name: name.into(),
        desktop_path: format!("/nonexistent/{name}.desktop").into(),
        update_source: source.into(),
        ..Default::default()
    }
}

fn catalogue(names: &[&str]) -> Vec<Rc<HubApp>> {
    let entry = |name: &&str| HubApp {
        name: (*name).into(),
        ..hub(name)
    };
    names.iter().map(entry).map(Rc::new).collect()
}

/// Each app's name, and whether it is installed and in the catalogue.
fn listed(apps: &[StoreApp]) -> Vec<(String, bool, bool)> {
    let row = |app: &StoreApp| {
        let name = app.entry(None).name;
        (name, app.installed.is_some(), app.hub.is_some())
    };
    apps.iter().map(row).collect()
}

#[test]
fn an_installed_app_replaces_its_catalogue_entry() {
    let apps = store_apps(
        &catalogue(&["Alpha", "Alpine"]),
        vec![
            installed("Alpha", "github:me/Alpha@latest:Alpha-*.AppImage"),
            installed("Tiled", ""),
        ],
        |_| None,
    );
    assert_eq!(
        listed(&apps),
        [
            ("Alpha".to_string(), true, true),
            ("Tiled".to_string(), true, false),
            ("Alpine".to_string(), false, true),
        ]
    );
}

#[test]
fn an_app_takes_the_entry_with_its_own_name() {
    let shared = |name: &str| {
        Rc::new(HubApp {
            name: name.into(),
            ..hub("tools")
        })
    };
    let entries = ["Notes-3.0", "NOTES", "Notes", "Player"].map(shared);
    let app = installed("Notes", "github:me/tools@latest:Notes-*.AppImage");
    let apps = store_apps(&entries, vec![app], |_| None);
    assert_eq!(apps[0].hub.as_ref().unwrap().name, "Notes");
    // One listed twice under the same name is not offered again.
    assert_eq!(
        listed(&apps[1..]),
        [
            ("Notes-3.0".to_string(), false, true),
            ("Player".to_string(), false, true),
        ]
    );
}

#[test]
fn two_copies_of_one_app_stay_separate() {
    let source = "github:me/Alpha@latest:Alpha-*.AppImage";
    let copies = vec![installed("One", source), installed("Two", source)];
    let apps = store_apps(&catalogue(&["Alpha"]), copies, |_| None);
    assert_eq!(apps.len(), 2);
    assert!(apps.iter().all(|app| app.hub.is_some()));
    assert_ne!(apps[0].key(), apps[1].key());
}

#[test]
fn an_app_is_known_by_the_entry_it_was_installed_from() {
    // Its recorded update source names another repository.
    let app = installed("Alpha", "github:other/repo@latest:*.AppImage");
    let origin = |_: &AppImageApp| Some("me/alpha#Alpha".to_string());
    let apps = store_apps(&catalogue(&["Alpha"]), vec![app], origin);
    assert_eq!(listed(&apps), [("Alpha".to_string(), true, true)]);
}

#[test]
fn installed_cards_name_their_state() {
    assert_eq!(chip(&AppStatus::Missing), ("File missing", "chip-err"));
    assert_eq!(chip(&AppStatus::Removing), ("Removing…", "chip-warn"));
    assert_eq!(chip(&AppStatus::Checking), ("Installed", "chip-ok"));
    let updating = AppStatus::Updating(Progress::default());
    assert_eq!(chip(&updating), ("Updating…", "chip-accent"));
    let current = AppStatus::Checked(UpdateCheck::UpToDate);
    assert_eq!(chip(&current), ("Installed", "chip-ok"));
}
