// SPDX-License-Identifier: GPL-3.0-or-later

use crate::backend::package::{Package, PkgMark, PkgState};
use crate::backend::package_store::PackageStore;
use crate::ui::dialog_util::Unfinished;
use crate::ui::window::build_window_state;
use crate::ui::window::busy::set_action_busy;
use crate::ui::window::geometry::WindowGeometry;
use crate::ui::window::layout::VERTICAL_PANEL_DETAIL_WIDTH;
use crate::ui::window::maintenance::dispatch_action;
use crate::ui::window::shortcuts::{escape, find, search_has_focus};
use crate::ui::window::smoke::{capture, drain_events, settle, settle_until};
use crate::ui::window::status::update_status_bar;
use gtk::prelude::*;
use std::rc::Rc;

/// Runs inside the existing single-thread GTK smoke test with an unprivileged
/// fixture store. Preview failures are exercised without starting privileged transactions.
pub fn smoke_test_compact_layout() {
    use crate::backend::package::PackageObject;

    let app = gtk::Application::new(
        Some("org.voidlinux.caerus.CompactTest"),
        gio::ApplicationFlags::NON_UNIQUE,
    );
    app.register(gio::Cancellable::NONE)
        .expect("register fixture application");
    let store = PackageStore::new();
    let packages = [
        (
            "firefox",
            "Mozilla Firefox web browser",
            PkgState::Installed,
        ),
        (
            "firefox-esr",
            "Firefox extended support release",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n",
            "Language packs for Firefox ESR",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n-de",
            "German language pack",
            PkgState::NotInstalled,
        ),
        (
            "firefox-esr-i18n-fr",
            "French language pack",
            PkgState::NotInstalled,
        ),
        (
            "firefox-i18n",
            "Language packs for Firefox",
            PkgState::NotInstalled,
        ),
        (
            "firefox-i18n-en-GB",
            "British English language pack",
            PkgState::NotInstalled,
        ),
        (
            "fd",
            "A simple, fast alternative to find",
            PkgState::NotInstalled,
        ),
        (
            "ripgrep",
            "Search tool that respects ignore files",
            PkgState::NotInstalled,
        ),
        ("nano", "Small, friendly text editor", PkgState::Installed),
    ]
    .into_iter()
    .map(|(name, description, state)| {
        PackageObject::new(Package {
            name: name.into(),
            short_desc: description.into(),
            state,
            version_available: Some("158.0_1".into()),
            version_installed: (state == PkgState::Installed).then(|| "158.0_1".into()),
            repository: Some("https://repo-default.voidlinux.org/current".into()),
            install_size: 311_741_645,
            download_size: 96_783_565,
            ..Package::default()
        })
    })
    .collect::<Vec<_>>();
    store.list().splice(0, 0, &packages);
    let state = build_window_state(
        &app,
        WindowGeometry {
            width: 1440,
            height: 940,
            ..WindowGeometry::default()
        },
        store.clone(),
        false,
    );
    state.sidebar.set_available_repositories(
        vec!["https://repo-default.voidlinux.org/current".into()],
        &Default::default(),
    );
    state.header.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");
    store.set_mark("ripgrep", PkgMark::Install);
    store.set_mark("fd", PkgMark::Install);
    store.set_mark("nano", PkgMark::Remove);
    update_status_bar(&state);
    state.window.present();
    settle();
    assert!(!state.narrow.get());
    assert!(
        state.sidebar.widget().width() <= 260,
        "sidebar must leave room for content"
    );
    assert!(
        state.detail_pane.widget().get_visible(),
        "the detail pane follows its toggle, as in 0.7"
    );
    // Rapid selection changes queue metadata replies while rows are recycled.
    for _ in 0..100 {
        for name in ["firefox", "firefox-esr", "firefox-esr-i18n-de"] {
            assert!(state.pkg_list.select_package_by_name(name));
            drain_events();
        }
    }
    assert!(state.pkg_list.select_package_by_name("firefox"));
    settle();
    assert_eq!(
        state
            .selected_pkg
            .borrow()
            .as_ref()
            .map(|pkg| pkg.name.as_str()),
        Some("firefox")
    );
    assert!(state.pending_bar.is_visible());
    assert!(state.header.btn_apply.is_sensitive());
    assert_eq!(state.pkg_list.visible_counts().0, 7);
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.right_paned.clone().upcast())
    );
    state.header.search_entry.grab_focus();
    assert!(
        search_has_focus(&state),
        "search delegates keyboard focus to its text child"
    );
    state.pkg_list.assert_compact_layout();
    capture(&state.window, "compact-wide");

    // Esc and Ctrl+F belong to an open store tab before the package search.
    let tab = || state.workflows.stack.visible_child_name();
    #[cfg(feature = "appimage")]
    {
        let store_pages = state.workflows.appimage_page.open_app_for_test();
        state.workflows.stack.set_visible_child_name("appimage");
        settle();
        assert_eq!(store_pages.visible_child_name().as_deref(), Some("app"));
        assert!(escape(&state));
        assert_eq!(store_pages.visible_child_name().as_deref(), Some("explore"));
        assert_eq!(state.header.search_entry.text(), "firefox");
        assert_eq!(tab().as_deref(), Some("appimage"));

        find(&state);
        settle();
        assert_eq!(tab().as_deref(), Some("appimage"));
        assert!(
            gtk::prelude::GtkWindowExt::focus(&state.window)
                .and_then(|focus| focus.ancestor(gtk::SearchEntry::static_type()))
                .is_some_and(|entry| entry.is_ancestor(state.workflows.appimage_page.widget())),
            "Ctrl+F must focus the store tab's own search"
        );
    }
    state.workflows.stack.set_visible_child_name("packages");
    settle();
    find(&state);
    settle();
    assert!(search_has_focus(&state));
    assert!(escape(&state));
    assert_eq!(state.header.search_entry.text(), "");
    assert!(!escape(&state), "nothing is left to undo");
    // The focused entry keeps Esc from the window and clears itself.
    state.header.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");
    state
        .header
        .search_entry
        .emit_by_name::<()>("stop-search", &[]);
    assert_eq!(state.header.search_entry.text(), "");
    assert_eq!(state.pkg_list.visible_counts().0, store.list().n_items());
    state
        .header
        .search_entry
        .emit_by_name::<()>("stop-search", &[]);
    assert_eq!(tab().as_deref(), Some("packages"));
    state.header.search_entry.set_text("firefox");
    state.pkg_list.set_search("firefox");

    // Desktop filters live in the restored sidebar and remain live after resizing.
    assert!(state.sidebar.widget().is_visible());
    assert_eq!(
        state
            .sidebar
            .section_widget(crate::ui::filter_sidebar::Section::Filters)
            .parent(),
        state
            .sidebar
            .section_widget(crate::ui::filter_sidebar::Section::Maintenance)
            .parent()
    );
    let filters = state.sidebar.preset_list_for_test();
    filters.select_row(filters.row_at_index(1).as_ref());
    assert_eq!(state.pkg_list.visible_counts().0, 1);
    assert_eq!(
        state
            .filters_button
            .child()
            .and_downcast::<gtk::Label>()
            .as_ref()
            .map(gtk::Label::text)
            .as_deref(),
        Some("Installed")
    );
    state.sidebar.reset_to_all();
    assert_eq!(
        state
            .filters_button
            .child()
            .and_downcast::<gtk::Label>()
            .as_ref()
            .map(gtk::Label::text)
            .as_deref(),
        Some("All packages")
    );
    assert_eq!(state.pkg_list.visible_counts().0, 7);

    // A long repository URL must not force a wider window.
    crate::ui::filter_sidebar::set_filter_button_label(
        &state.repositories_button,
        "https://a-repository-with-a-long-hostname.example.org/extra/packages/x86_64/current",
    );
    // Exercise real resize allocation as well as the resulting reparenting.
    // Cross the breakpoint before requesting the final narrow size: native
    // window managers first honor the current header's minimum width.
    state.window.set_default_size(900, 760);
    settle();
    assert!(
        state.window.measure(gtk::Orientation::Horizontal, -1).0 <= 640,
        "the narrow layout must permit a 640px window: header {}",
        state.header.bar.measure(gtk::Orientation::Horizontal, -1).0,
    );
    state.window.set_default_size(640, 760);
    settle();
    assert!(state.narrow.get());
    assert!(state.filter_row.is_visible());
    assert!(!state.sidebar.widget().is_visible());
    // A running apply sequence locks every entry point, including the
    // narrow actions menu and the review bar.
    set_action_busy(&state, true);
    for (name, widget) in [
        ("pages", state.workflows.stack.upcast_ref::<gtk::Widget>()),
        ("narrow filters", state.filter_row.upcast_ref()),
        ("review bar", state.pending_bar.upcast_ref()),
        ("sidebar", state.sidebar.widget().upcast_ref()),
    ] {
        assert!(!widget.is_sensitive(), "{name} must be locked while busy");
    }
    let windows = gtk::Window::list_toplevels().len();
    dispatch_action(&state, crate::ui::filter_sidebar::SidebarAction::FindOwner);
    settle();
    assert_eq!(
        gtk::Window::list_toplevels().len(),
        windows,
        "actions must not open while busy"
    );
    set_action_busy(&state, false);
    // APK has no reinstall: its preview refuses one before any dialog.
    #[cfg(feature = "xbps")]
    {
        use crate::ui::window::apply::on_reinstall_requested;
        use crate::ui::window::smoke::button_named;
        let marked_before = state.store.count_marked();
        on_reinstall_requested(&state, "caerus-nonexistent-preview-fixture");
        assert!(state.action_busy.get());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let dialog = loop {
            settle();
            if let Some(dialog) = gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
                .find(|window| window.title().as_deref() == Some("Confirm Changes"))
            {
                break dialog;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "reinstall must open a preview confirmation"
            );
        };
        assert!(!button_named(dialog.upcast_ref(), "Preview required")
            .unwrap()
            .is_sensitive());
        button_named(dialog.upcast_ref(), "Cancel")
            .unwrap()
            .emit_clicked();
        assert!(!state.action_busy.get());
        assert_eq!(state.store.count_marked(), marked_before);
        assert!(state.workflows.stack.is_sensitive());
        assert!(state.pending_bar.is_sensitive());
    }
    assert!(
        state.window.width() <= 660,
        "content should fit narrow width: window {}, header {}, filters {}, navigation {}, table {}",
        state.window.width(), state.header.bar.width(), state.filter_row.width(),
        state.workflows.navigation.width(), state.right_paned.width(),
    );
    crate::ui::filter_sidebar::set_filter_button_label(
        &state.repositories_button,
        "All repositories",
    );
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.detail_page.clone().upcast())
    );
    assert!(state.pkg_list.select_package_by_name("firefox-esr"));
    settle();
    assert_eq!(
        state.workflows.stack.visible_child_name().as_deref(),
        Some("details")
    );
    capture(&state.window, "compact-narrow-details");
    state.workflows.stack.set_visible_child_name("packages");
    settle();
    capture(&state.window, "compact-narrow");
    assert_eq!(
        store.count_marked(),
        3,
        "resizing and selection must preserve the queue"
    );

    state.window.set_default_size(1440, 940);
    // The first wide frame still has the divider placed from an estimate; the
    // next one corrects it against the real width.
    let details_restored = || {
        !state.narrow.get()
            && state.right_paned.position()
                == state.right_paned.width() - VERTICAL_PANEL_DETAIL_WIDTH
    };
    settle_until(details_restored);
    assert!(!state.narrow.get());
    assert_eq!(
        state.detail_pane.widget().parent(),
        Some(state.right_paned.clone().upcast())
    );
    assert_eq!(store.count_marked(), 3);
    assert!(
        state.detail_pane.widget().width() >= 260,
        "returning to wide layout must restore room for package details: inspector {}, paned {}, position {}",
        state.detail_pane.widget().width(), state.right_paned.width(), state.right_paned.position(),
    );
    // Widening behind another page must not size the hidden paned from its
    // stale narrow width. By way of 900x760 again: the wide header does not
    // fit in 640, and only the narrow layout lets the window get that small.
    state.window.set_default_size(900, 760);
    settle();
    state.window.set_default_size(640, 760);
    let narrowed = || state.narrow.get() && state.right_paned.width() <= 660;
    settle_until(narrowed);
    assert!(narrowed(), "the window must be narrow before it widens");
    state.workflows.stack.set_visible_child_name("updates");
    settle();
    state.window.set_default_size(1440, 940);
    settle_until(|| !state.narrow.get());
    assert!(!state.narrow.get(), "the window must widen behind Updates");
    settle();
    state.workflows.stack.set_visible_child_name("packages");
    settle_until(|| state.right_paned.width() > 1000 && details_restored());
    let details = state.detail_pane.widget().width();
    assert!(
        (260..=VERTICAL_PANEL_DETAIL_WIDTH).contains(&details),
        "widening on another page must keep the details width: inspector {}, paned {}, position {}",
        details,
        state.right_paned.width(),
        state.right_paned.position(),
    );
    assert!(state.pkg_list.select_package_by_name("firefox"));
    #[cfg(feature = "adwaita")]
    let previous_scheme = {
        let manager = adw::StyleManager::default();
        let previous = manager.color_scheme();
        manager.set_color_scheme(adw::ColorScheme::ForceDark);
        previous
    };
    #[cfg(not(feature = "adwaita"))]
    let previous_scheme = {
        let settings = gtk::Settings::default().expect("GTK settings available on test display");
        let previous = settings.is_gtk_application_prefer_dark_theme();
        settings.set_gtk_application_prefer_dark_theme(true);
        previous
    };
    settle();
    capture(&state.window, "compact-dark");
    #[cfg(feature = "adwaita")]
    adw::StyleManager::default().set_color_scheme(previous_scheme);
    #[cfg(not(feature = "adwaita"))]
    gtk::Settings::default()
        .unwrap()
        .set_gtk_application_prefer_dark_theme(previous_scheme);
    let unfinished = Unfinished::begin();
    state.window.close();
    settle();
    assert!(state.window.is_visible(), "closed during AppImage work");
    drop(unfinished);
    // Destroy directly: the test never writes the user's saved geometry.
    state.window.destroy();

    // A saved narrow size must fit immediately, before a desktop allocation.
    let saved_narrow = build_window_state(
        &app,
        WindowGeometry {
            width: 640,
            height: 760,
            ..WindowGeometry::default()
        },
        PackageStore::new(),
        false,
    );
    saved_narrow.window.present();
    settle();
    assert!(saved_narrow.narrow.get());
    assert!(
        saved_narrow.window.width() <= 660,
        "restored narrow windows must fit"
    );
    saved_narrow.window.destroy();

    // Opt in only on a machine with repository metadata: no sync or helper is used.
    if std::env::var_os("CAERUS_TEST_LOCAL_STARTUP").is_some() {
        let store = PackageStore::new();
        let completed = Rc::new(std::cell::Cell::new(None));
        let observed = completed.clone();
        store.connect_load_finished(move |count| observed.set(Some(count)));
        let state = build_window_state(
            &app,
            WindowGeometry {
                width: 1440,
                height: 940,
                ..WindowGeometry::default()
            },
            store.clone(),
            true,
        );
        state.window.present();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while completed.get().is_none() && std::time::Instant::now() < deadline {
            settle();
        }
        let count = completed
            .get()
            .expect("cached repository data should load without a refresh");
        assert!(
            count > 0,
            "local repository metadata is required for this opt-in test"
        );
        assert_eq!(state.pkg_list.visible_counts().0, count);
        assert!(!state.sync_at_launch.get());
        state.pkg_list.assert_cached_rows_survive_refresh();
        capture(&state.window, "cached-startup");
        if state.pkg_list.select_package_by_name("firefox") {
            settle();
            capture(&state.window, "compact-inventory");
        }
        completed.set(None);
        store.load_async();
        assert_eq!(
            state.pkg_list.visible_counts().0,
            count,
            "reload must retain existing packages"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while completed.get().is_none() && std::time::Instant::now() < deadline {
            settle();
        }
        assert_eq!(
            completed.get(),
            Some(count),
            "a local reload should not be needed to discover more packages"
        );
        state.workflows.discover_button.set_active(true);
        settle();
        capture(&state.window, "discover-sections");
        state.workflows.discovery.show_for_test("Graphics", "");
        settle();
        capture(&state.window, "discover-category");
        if state.workflows.discovery.show_for_test("", "gimp") {
            settle();
            capture(&state.window, "discover-app");
        }
        state.window.destroy();
    }
}
