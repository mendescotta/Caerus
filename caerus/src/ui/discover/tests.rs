// SPDX-License-Identifier: GPL-3.0-or-later
use super::app_page::show_app;
use super::browse::{results_title, set_query, show_category};
use super::cards::entry_of;
use super::explore::{recommendations, render_explore};
use super::*;
use crate::backend::package::{PackageObject, PkgMark, PkgState};
use crate::ui::catalog::FEATURED;
use crate::ui::discover_items::default_offer;
use crate::ui::store_parts::AppCard;
use std::time::{Duration, Instant};

/// Enough of one category to fill more than a window, and one of another.
fn packages() -> Vec<Package> {
    let app = |name: String, desc: &str| Package {
        name,
        short_desc: desc.into(),
        state: PkgState::Upgradable,
        version_installed: Some("1".into()),
        version_available: Some("2".into()),
        ..Package::default()
    };
    let mut packages: Vec<_> = (0..90)
        .map(|n| app(format!("browser-{n:02}"), "A web browser"))
        .collect();
    packages.extend((0..90).map(|n| app(format!("player-{n:02}"), "A video player")));
    packages
}

fn discover(packages: &[Package]) -> (Discover, PackageStore) {
    let store = PackageStore::new();
    let objects: Vec<_> = packages.iter().cloned().map(PackageObject::new).collect();
    store.list().splice(0, 0, &objects);
    let discover = Discover::new(Rc::default());
    discover.connect_store(store.clone(), || {});
    discover.set_packages(packages);
    (discover, store)
}

fn system(package: &str) -> OfferKey {
    OfferKey::System(package.into())
}

fn in_window(discover: &Discover) -> gtk::Window {
    let window = gtk::Window::new();
    window.set_default_size(800, 500);
    window.set_child(Some(discover.widget()));
    window.present();
    window
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let context = glib::MainContext::default();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        if !context.iteration(false) {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Lets GTK lay out and draw what was just changed. Counts frames, since
/// a busy machine may not draw any in a fixed time.
fn settle(discover: &Discover) {
    let frames = Rc::new(Cell::new(0));
    let counted = frames.clone();
    discover.widget().add_tick_callback(move |_, _| {
        counted.set(counted.get() + 1);
        if counted.get() < 10 {
            glib::ControlFlow::Continue
        } else {
            glib::ControlFlow::Break
        }
    });
    let start = Instant::now();
    wait_until("ten frames", || {
        frames.get() >= 10 && start.elapsed() >= Duration::from_millis(200)
    });
}

fn scroll(grid: &gtk::GridView) -> f64 {
    grid.vadjustment().map_or(0.0, |adj| adj.value())
}

#[test]
fn results_are_counted() {
    assert_eq!(results_title(0), "No results");
    assert_eq!(results_title(1), "1 application");
    assert_eq!(results_title(700), "700 applications");
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn a_mark_changes_only_its_card_and_keeps_the_place() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        show_category(inner, "Web");
        let grid = &inner.category_grid;
        wait_until("a long grid", || {
            grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
        });
        grid.vadjustment().unwrap().set_value(900.0);
        settle(&discover);
        let place = scroll(grid);
        assert!(place > 500.0, "{place}");
        let chips = || -> Vec<_> {
            let items = inner.category.iter::<glib::Object>().flatten();
            items
                .map(|item| entry_of(&item).unwrap().offers[0].chip)
                .collect()
        };
        let before = chips();

        store.set_mark("browser-40", PkgMark::Upgrade);
        discover.refresh_marks();
        settle(&discover);
        assert_eq!(scroll(grid), place);
        let after = chips();
        let changed: Vec<_> = (0..90).filter(|&i| before[i] != after[i]).collect();
        assert_eq!(changed, [40]);
        assert_eq!(after[40], Some(("Update queued", "chip-accent")));
        assert_eq!(shown_chip(grid, "browser-40"), "Update queued");
        assert_eq!(shown_chip(grid, "browser-41"), "Update available");

        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn another_category_or_search_starts_at_its_top() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, _store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        let go = |page: &str, second: bool| match (page, second) {
            ("category", false) => show_category(inner, "Web"),
            ("category", true) => show_category(inner, "Video"),
            (_, false) => set_query(inner, "browser"),
            (_, true) => set_query(inner, "player"),
        };
        for (page, grid) in [
            ("category", &inner.category_grid),
            ("results", &inner.results_grid),
        ] {
            // Also from further down, and while another page is shown.
            for (place, elsewhere) in [(900.0, false), (3000.0, false), (900.0, true)] {
                go(page, false);
                wait_until("a long grid", || {
                    grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
                });
                settle(&discover);
                grid.vadjustment().unwrap().set_value(place);
                settle(&discover);
                assert!(scroll(grid) > 500.0);
                if elsewhere {
                    inner.pages.stack.set_visible_child_name("explore");
                    settle(&discover);
                }
                go(page, true);
                settle(&discover);
                assert_eq!(scroll(grid), 0.0, "{page} from {place}, {elsewhere}");
            }
        }
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn the_app_page_button_queues_and_keeps_the_focus() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        show_app(inner, &system("browser-03"), "explore");
        let button = || {
            let first = inner.pages.app.actions.first_child();
            first.and_downcast::<gtk::Button>().unwrap()
        };
        wait_until("the page", || button().is_mapped());
        assert_eq!(button().label().as_deref(), Some("Update"));
        assert!(button().grab_focus());
        button().emit_clicked();
        assert_eq!(
            store.state_and_mark("browser-03"),
            Some((PkgState::Upgradable, PkgMark::Upgrade))
        );
        assert_eq!(button().label().as_deref(), Some("Cancel change"));
        assert!(inner.pages.app.note.is_visible());
        assert_eq!(
            gtk::prelude::GtkWindowExt::focus(&window),
            Some(button().upcast())
        );
        button().emit_clicked();
        assert_eq!(button().label().as_deref(), Some("Update"));
        assert!(!inner.pages.app.note.is_visible());
        window.destroy();
    });
}

fn focus_of(window: &gtk::Window) -> Option<gtk::Widget> {
    gtk::prelude::GtkWindowExt::focus(window)
}

/// The name on the card that has the focus.
fn focused_card(window: &gtk::Window) -> Option<String> {
    let focus = focus_of(window)?;
    let root = focus.first_child().and_downcast::<gtk::Box>()?;
    AppCard::find(&root).map(|card| card.name.text().to_string())
}

/// The chip on the card of `name`, which must be on screen.
fn shown_chip(grid: &gtk::GridView, name: &str) -> String {
    let mut cell = grid.first_child();
    while let Some(current) = cell {
        let root = current.first_child().and_downcast::<gtk::Box>();
        let card = root.as_ref().and_then(AppCard::find);
        if let Some(card) = card.filter(|card| card.name.text() == name) {
            return card.chip.text().to_string();
        }
        cell = current.next_sibling();
    }
    panic!("no card for {name}");
}

fn button_labelled(widget: &gtk::Widget, label: &str) -> Option<gtk::Button> {
    if let Some(button) = widget.downcast_ref::<gtk::Button>() {
        let mut inside = button.child();
        while let Some(child) = inside {
            if let Some(text) = child.downcast_ref::<gtk::Label>() {
                return (text.text() == label).then(|| button.clone());
            }
            inside = child.first_child().or_else(|| child.next_sibling());
        }
        return None;
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = button_labelled(&current, label) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

/// Queues or cancels the shown app's change, then leaves its page.
fn queue_and_leave(discover: &Discover, by_escape: bool) {
    let pages = &discover.inner.pages;
    settle(discover);
    let button = pages.app.actions.first_child();
    let button = button.and_downcast::<gtk::Button>().unwrap();
    assert!(button.grab_focus());
    button.emit_clicked();
    settle(discover);
    if by_escape {
        assert!(discover.handle_escape());
    } else {
        let page = pages.stack.visible_child().unwrap();
        let back = button_labelled(&page, "Back").unwrap();
        assert!(back.grab_focus());
        back.emit_clicked();
    }
    settle(discover);
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn leaving_a_queued_app_returns_to_its_card() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, _store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        for page in ["category", "results"] {
            let grid = if page == "category" {
                show_category(inner, "Web");
                &inner.category_grid
            } else {
                inner.search.set_text("browser");
                set_query(inner, "browser");
                &inner.results_grid
            };
            wait_until("a long grid", || {
                grid.vadjustment().is_some_and(|adj| adj.upper() > 2000.0)
            });
            for by_escape in [false, true] {
                grid.scroll_to(40, gtk::ListScrollFlags::FOCUS, None);
                assert!(grid.grab_focus());
                settle(&discover);
                // Away from the edge, where merely showing it would put it.
                let edge = scroll(grid);
                grid.vadjustment().unwrap().set_value(edge + 120.0);
                settle(&discover);
                let place = scroll(grid);
                assert!(place > 500.0 && place > edge, "{place}");
                let card = focused_card(&window);
                assert!(card.is_some());
                grid.emit_by_name::<()>("activate", &[&40u32]);
                queue_and_leave(&discover, by_escape);
                let shown = inner.pages.stack.visible_child_name();
                assert_eq!(shown.as_deref(), Some(page));
                let now = scroll(grid);
                assert!(
                    (now - place).abs() <= 1.0,
                    "{page}, Esc {by_escape}: {place} became {now}"
                );
                assert_eq!(focused_card(&window), card);
            }
        }
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn leaving_a_queued_app_returns_to_its_recommendation() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, _store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        let card = || {
            let child = inner.recommended.cards.child_at_index(1)?;
            child.child().and_downcast::<gtk::Button>()
        };
        wait_until("the front page", || card().is_some_and(|c| c.is_mapped()));
        assert!(card().unwrap().grab_focus());
        let name = focused_card(&window);
        assert!(name.is_some());
        card().unwrap().emit_clicked();
        queue_and_leave(&discover, false);
        assert_eq!(focused_card(&window), name);
        window.destroy();
    });
}

/// Typing a search on an app page, or opening another category later,
/// must not send the focus to the app seen before.
#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn only_leaving_an_app_focuses_its_card() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, _store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        show_category(inner, "Web");
        settle(&discover);
        show_app(inner, &system("browser-40"), "category");
        settle(&discover);
        assert!(inner.search.grab_focus());
        set_query(inner, "browser");
        settle(&discover);
        assert!(focus_of(&window).is_some_and(|f| f.is_ancestor(&inner.search)));
        assert_eq!(scroll(&inner.results_grid), 0.0);
        set_query(inner, "");
        show_category(inner, "Web");
        settle(&discover);
        assert_eq!(scroll(&inner.category_grid), 0.0);
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn a_refresh_keeps_the_focus_on_the_same_button() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, store) = discover(&packages());
        let window = in_window(&discover);
        let inner = &discover.inner;
        show_app(inner, &system("browser-03"), "explore");
        settle(&discover);
        let details = || inner.pages.app.actions.last_child().unwrap();
        assert!(details().grab_focus());
        store.set_mark("browser-40", PkgMark::Upgrade);
        discover.refresh_marks();
        settle(&discover);
        assert_eq!(focus_of(&window), Some(details()));
        window.destroy();
    });
}

#[test]
#[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
fn the_view_is_freed_when_dropped() {
    crate::ui::run_on_gtk_thread(|| {
        let (discover, _store) = discover(&packages());
        let window = in_window(&discover);
        show_category(&discover.inner, "Web");
        set_query(&discover.inner, "browser");
        show_app(&discover.inner, &system("browser-01"), "results");
        settle(&discover);
        window.destroy();
        drop(window);
        let weak = Rc::downgrade(&discover.inner);
        drop(discover);
        assert!(weak.upgrade().is_none());
    });
}

#[cfg(any(feature = "flatpak", feature = "appimage"))]
fn buttons(inner: &Inner) -> Vec<String> {
    let children = inner.pages.app.actions.observe_children();
    let buttons = children.iter::<glib::Object>().flatten();
    buttons
        .filter_map(|b| b.downcast::<gtk::Button>().ok()?.label())
        .map(Into::into)
        .collect()
}

#[cfg(feature = "flatpak")]
mod flatpaks {
    use super::*;
    use crate::backend::flatpak::{FlatpakApp, FlatpakStore};
    use crate::backend::flatpak_session::FlatpakScope;
    use crate::backend::session::Session;
    use crate::backend::transaction::DisconnectReason;

    /// Notes what would run instead of running it.
    #[derive(Default)]
    struct Recorder(RefCell<Vec<String>>);

    impl Session for Recorder {
        fn connect_log(&self, _f: Box<dyn Fn(&str)>) -> u64 {
            0
        }
        fn disconnect_log(&self, _id: u64) {}
        fn connect_disconnected(&self, _f: Box<dyn Fn(DisconnectReason)>) -> u64 {
            0
        }
        fn disconnect_disconnected(&self, _id: u64) {}
        fn run_batch(&self, commands: Vec<String>, _done: Box<dyn FnOnce(bool)>) {
            self.0.borrow_mut().extend(commands);
        }
    }

    const ID: &str = "org.gnome.Loupe";

    fn flatpak(id: &str, installed: bool) -> FlatpakApp {
        FlatpakApp {
            id: id.into(),
            name: "Loupe".into(),
            branch: "stable".into(),
            arch: "x86_64".into(),
            remote: "flathub".into(),
            installed,
            ..FlatpakApp::default()
        }
    }

    struct Setup {
        discover: Discover,
        flatpaks: FlatpakStore,
        packages: PackageStore,
        ran: Rc<Recorder>,
    }

    /// Loupe as a package and, once `flatpaks` answers, as a Flatpak.
    fn setup(state: PkgState) -> Setup {
        let loupe = Package {
            name: "loupe".into(),
            state,
            short_desc: "Pictures".into(),
            version_available: Some("1".into()),
            ..Package::default()
        };
        let (discover, packages) = discover(&[loupe]);
        let flatpaks = FlatpakStore::fixture();
        let ran = Rc::new(Recorder::default());
        let scope = Rc::new(Cell::new(FlatpakScope::System));
        discover.set_flatpak(FlatpakSource::new(flatpaks.clone(), ran.clone(), scope));
        Setup {
            discover,
            flatpaks,
            packages,
            ran,
        }
    }

    fn choices(inner: &Inner) -> Vec<gtk::CheckButton> {
        let children = inner.pages.app.offers.observe_children();
        children
            .iter::<glib::Object>()
            .flatten()
            .filter_map(|child| child.downcast().ok())
            .collect()
    }

    fn choose_flatpak(inner: &Inner) {
        choices(inner)[1].set_active(true);
        wait_until("the Flatpak", || {
            buttons(inner)
                .iter()
                .all(|label| label != "Package details")
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_app_with_two_sources_lets_you_choose() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            setup.flatpaks.answer(Ok(vec![flatpak(ID, false)]));
            assert_eq!(inner.entries.borrow().len(), 1);
            show_app(inner, &system("loupe"), "explore");
            assert_eq!(choices(inner).len(), 2);
            assert_eq!(buttons(inner), ["Install", "Package details"]);
            choose_flatpak(inner);
            assert_eq!(buttons(inner), ["Install Flatpak"]);
            // Another program with the same name stays another app.
            setup
                .flatpaks
                .answer(Ok(vec![flatpak("org.other.Loupe", false)]));
            assert_eq!(inner.entries.borrow().len(), 2);
            assert_eq!(buttons(inner), ["Install", "Package details"]);
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_reload_keeps_the_page_and_the_choice() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            let page = || inner.pages.stack.visible_child_name();
            show_app(inner, &system("loupe"), "explore");
            setup.flatpaks.answer(Ok(vec![flatpak(ID, false)]));
            assert_eq!(page().as_deref(), Some("app"));
            choose_flatpak(inner);
            setup.flatpaks.answer(Ok(vec![flatpak(ID, true)]));
            assert_eq!(page().as_deref(), Some("app"));
            assert_eq!(buttons(inner), ["Update", "Remove"]);
            assert!(choices(inner)[1].is_active());
            // Without its package and Flatpak the app is gone.
            setup.discover.set_packages(&[]);
            setup.flatpaks.answer(Ok(Vec::new()));
            assert_eq!(page().as_deref(), Some("explore"));
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn each_installed_source_has_its_own_remove() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::Installed);
            let inner = &setup.discover.inner;
            let window = in_window(&setup.discover);
            setup.flatpaks.answer(Ok(vec![flatpak(ID, true)]));
            show_app(inner, &system("loupe"), "explore");
            assert_eq!(buttons(inner), ["Remove", "Package details"]);
            choose_flatpak(inner);
            assert_eq!(buttons(inner), ["Update", "Remove"]);
            let remove = inner.pages.app.actions.last_child();
            remove.and_downcast::<gtk::Button>().unwrap().emit_clicked();
            assert!(setup.ran.0.borrow().is_empty(), "it must ask first");
            let question = gtk::Window::list_toplevels()
                .into_iter()
                .find(|top| top.is_visible() && *top != window)
                .expect("a question");
            button_labelled(&question, "Remove").unwrap().emit_clicked();
            wait_until("the command", || !setup.ran.0.borrow().is_empty());
            assert_eq!(
                *setup.ran.0.borrow(),
                ["FLATPAK_REMOVE app/org.gnome.Loupe/x86_64/stable"]
            );
            assert_eq!(setup.packages.count_marked(), 0);
            for top in gtk::Window::list_toplevels() {
                if let Ok(top) = top.downcast::<gtk::Window>() {
                    top.destroy();
                }
            }
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_failed_flatpak_load_leaves_packages_usable() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            setup.flatpaks.answer(Err("no flatpak today"));
            let status = inner.head.last_child().unwrap();
            assert!(status.is_visible());
            assert!(button_labelled(&status, "Retry").unwrap().is_visible());
            show_app(inner, &system("loupe"), "explore");
            assert_eq!(buttons(inner), ["Install", "Package details"]);
            setup.flatpaks.answer(Ok(Vec::new()));
            assert!(!status.is_visible());
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_stable_branch_is_chosen_first() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            let beta = FlatpakApp {
                branch: "beta".into(),
                ..flatpak("org.a.A", false)
            };
            let apps = vec![beta.clone(), flatpak("org.a.A", false)];
            setup.flatpaks.answer(Ok(apps));
            let entries = inner.entries.borrow().clone();
            let offer = default_offer(entries.last().unwrap()).unwrap();
            let OfferKey::Flatpak(key) = &offer.key else {
                panic!("not a Flatpak")
            };
            assert_eq!(key.branch, "stable");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_category_is_sorted_by_name() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            let named = |id: &str, name: &str| FlatpakApp {
                name: name.into(),
                ..flatpak(id, false)
            };
            let apps = vec![named("org.a.A", "zebra"), named("org.b.B", "Ant")];
            setup.flatpaks.answer(Ok(apps));
            show_category(inner, "Uncategorized");
            let names: Vec<_> = (0..2)
                .filter_map(|i| entry_of(&inner.category.item(i)?))
                .map(|entry| entry.name)
                .collect();
            assert_eq!(names, ["Ant", "zebra"]);
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn actions_wait_for_a_load_and_for_the_window() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            let inner = &setup.discover.inner;
            let _window = in_window(&setup.discover);
            let install = || {
                let button = inner.pages.app.actions.first_child();
                button.and_downcast::<gtk::Button>().unwrap()
            };
            setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", false)]));
            let key = inner.entries.borrow().last().and_then(first_key).cloned();
            show_app(inner, &key.unwrap(), "explore");
            setup.flatpaks.load_async();
            assert!(!install().is_sensitive(), "the list may be about to change");
            setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", false)]));
            assert!(install().is_sensitive());
            // The window is busy with another privileged action.
            let source = inner.flatpak.borrow().clone().unwrap();
            source.guard_system_actions(|| false, || {});
            install().emit_clicked();
            assert!(setup.ran.0.borrow().is_empty());
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_other_installation_leaves_nothing_behind() {
        crate::ui::run_on_gtk_thread(|| {
            let setup = setup(PkgState::NotInstalled);
            setup.flatpaks.answer(Ok(vec![flatpak("org.a.A", true)]));
            assert_eq!(setup.discover.inner.entries.borrow().len(), 2);
            setup.flatpaks.set_scope(FlatpakScope::User);
            assert_eq!(setup.discover.inner.entries.borrow().len(), 1);
        });
    }
}

#[cfg(feature = "appimage")]
mod appimages {
    use super::*;
    use crate::backend::appimage::{AppImageApp, InstallIdentity};
    use crate::backend::appimage_hub::HubApp;
    use crate::backend::appimage_update::{Release, UpdateCheck};

    fn installed(name: &str, version: &str) -> AppImageApp {
        let me = std::env::current_exe().unwrap();
        AppImageApp {
            name: name.into(),
            desktop_path: format!("/nonexistent/{name}.desktop").into(),
            appimage_path: me.clone(),
            version: version.into(),
            update_source: format!("github:me/{name}@latest:{name}-*.AppImage"),
            identity: InstallIdentity::for_fixture(&me),
            ..Default::default()
        }
    }

    fn hub(name: &str) -> HubApp {
        HubApp {
            name: name.into(),
            description: "A tool".into(),
            categories: vec!["Game".into()],
            author: None,
            license: None,
            icon: None,
            github: ("me".into(), name.into()),
        }
    }

    fn setup() -> (Discover, Rc<AppImageSource>) {
        let (discover, _) = discover(&[]);
        let source = AppImageSource::for_test();
        discover.set_appimage(source.clone());
        (discover, source)
    }

    fn open(inner: &Rc<Inner>, name: &str) {
        let app = {
            let entries = inner.entries.borrow();
            let entry = entries.iter().find(|entry| entry.name == name);
            first_key(entry.expect("the app is listed"))
                .unwrap()
                .clone()
        };
        show_app(inner, &app, "explore");
    }

    fn page(inner: &Inner) -> String {
        inner.pages.stack.visible_child_name().unwrap().into()
    }

    const INSTALLED: [&str; 4] = ["Open", "Check for Updates", "Launch Options…", "Remove"];

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_offline_catalogue_leaves_installed_apps_usable() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let inner = &discover.inner;
            source.set_for_test(Vec::new(), vec![installed("Tiled", "1")]);
            source.fail_for_test("no network");
            assert!(source.status().is_visible());
            render_explore(inner);
            assert!(inner.installed.cards.child_at_index(0).is_some());
            open(inner, "Tiled");
            assert_eq!(buttons(inner), INSTALLED);
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_page_follows_its_app_through_install_update_and_removal() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let inner = &discover.inner;
            let set = |apps| source.set_for_test(vec![hub("One"), hub("Two")], apps);
            set(Vec::new());
            assert_eq!(inner.entries.borrow().len(), 2);
            open(inner, "One");
            assert_eq!(buttons(inner), ["Install AppImage"]);
            for version in ["1", "2"] {
                set(vec![installed("One", version)]);
                assert_eq!(page(inner), "app");
                assert_eq!(inner.pages.app.name.text(), "One");
                assert_eq!(buttons(inner), INSTALLED);
                assert!(has_label(inner.pages.app.tiles.upcast_ref(), version));
            }
            // Still in the catalogue, so it can be installed again.
            set(Vec::new());
            assert_eq!(page(inner), "app");
            assert_eq!(buttons(inner), ["Install AppImage"]);
            // An app from elsewhere is gone for good.
            set(vec![installed("Own", "1")]);
            open(inner, "Own");
            set(Vec::new());
            assert_eq!(page(inner), "explore");
        });
    }

    fn update() -> UpdateCheck {
        UpdateCheck::Available(Release {
            tag: String::new(),
            download_url: String::new(),
            revision: String::new(),
            sha256: None,
            size: None,
        })
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_focus_stays_on_its_button_when_update_comes_and_goes() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let inner = &discover.inner;
            let _window = in_window(&discover);
            let app = installed("Tiled", "1");
            source.set_for_test(Vec::new(), vec![app.clone()]);
            open(inner, "Tiled");
            let actions = &inner.pages.app.actions;
            let focused = || {
                let button = actions.focus_child().and_downcast::<gtk::Button>();
                button.and_then(|button| button.label()).unwrap_or_default()
            };
            let options = actions.observe_children().item(2);
            options.and_downcast::<gtk::Button>().unwrap().grab_focus();
            assert_eq!(focused(), "Launch Options…");
            source.checked_for_test(&app, update());
            assert_eq!(buttons(inner)[1], "Update");
            assert_eq!(focused(), "Launch Options…");
            source.checked_for_test(&app, UpdateCheck::UpToDate);
            assert_eq!(buttons(inner), INSTALLED);
            assert_eq!(focused(), "Launch Options…");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn an_app_being_updated_can_only_be_opened() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let app = installed("Tiled", "1");
            source.set_for_test(Vec::new(), vec![app.clone()]);
            open(&discover.inner, "Tiled");
            source.updating_for_test(&app);
            let children = discover.inner.pages.app.actions.observe_children();
            let usable: Vec<_> = (0..children.n_items())
                .filter_map(|i| children.item(i).and_downcast::<gtk::Button>())
                .filter(gtk::Button::is_sensitive)
                .filter_map(|button| button.label())
                .collect();
            assert_eq!(usable, ["Open"]);
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn removing_one_of_two_copies_leaves_the_page() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let inner = &discover.inner;
            let copy = AppImageApp {
                desktop_path: "/nonexistent/copy.desktop".into(),
                ..installed("One", "2")
            };
            source.set_for_test(vec![hub("One")], vec![installed("One", "1"), copy.clone()]);
            open(inner, "One");
            source.set_for_test(vec![hub("One")], vec![copy]);
            assert_eq!(page(inner), "explore");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn the_catalogue_is_not_recommended() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            source.set_for_test(vec![hub(FEATURED[0]), hub("Game")], Vec::new());
            assert_eq!(recommendations(&discover.inner.entries.borrow()).len(), 0);
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_missing_file_can_only_be_removed() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            let gone = AppImageApp {
                identity: InstallIdentity::default(),
                ..installed("Gone", "1")
            };
            source.set_for_test(Vec::new(), vec![gone]);
            open(&discover.inner, "Gone");
            assert_eq!(buttons(&discover.inner), ["Remove"]);
            let note = discover.inner.pages.app.note.text();
            assert!(note.starts_with("AppImage file is missing"), "{note}");
        });
    }

    #[test]
    #[ignore = "requires a GTK display; run with --ignored --test-threads=1"]
    fn a_dropped_discover_frees_its_appimages() {
        crate::ui::run_on_gtk_thread(|| {
            let (discover, source) = setup();
            source.set_for_test(vec![hub("One")], vec![installed("Own", "1")]);
            open(&discover.inner, "Own");
            let (inner, weak) = (Rc::downgrade(&discover.inner), Rc::downgrade(&source));
            drop((discover, source));
            assert!(inner.upgrade().is_none());
            assert!(weak.upgrade().is_none());
        });
    }

    fn has_label(widget: &gtk::Widget, text: &str) -> bool {
        widget
            .downcast_ref::<gtk::Label>()
            .is_some_and(|label| label.text() == text)
            || std::iter::successors(widget.first_child(), WidgetExt::next_sibling)
                .any(|child| has_label(&child, text))
    }
}
