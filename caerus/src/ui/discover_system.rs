// SPDX-License-Identifier: GPL-3.0-or-later
//! System packages as a source of Discover: its catalogue apps that the enabled
//! repositories have, and the actions their pages offer.
use super::catalog::{category_icon, discovered_apps, DiscoverApp};
use super::discover_items::{Entry, Icon, Offer, OfferKey};
use super::store_parts::{clear_icon_tile, set_icon_tile, tile, AppPage, PAGE_ICON};
use crate::backend::package::{pkg_format_size, Package, PkgMark, PkgState};
use crate::backend::package_store::PackageStore;
use crate::ui::{deps_confirm, remove_confirm};
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Opens a package in the package list.
pub(super) type OpenPackage = Rc<RefCell<Option<Box<dyn Fn(&str)>>>>;

pub(super) struct SystemSource {
    available: RefCell<Vec<(DiscoverApp, Package)>>,
    store: RefCell<Option<PackageStore>>,
    on_marks_changed: RefCell<Option<Box<dyn Fn()>>>,
    open: OpenPackage,
}

impl SystemSource {
    pub(super) fn new(open: OpenPackage) -> Rc<Self> {
        Rc::new(Self {
            available: RefCell::default(),
            store: RefCell::default(),
            on_marks_changed: RefCell::default(),
            open,
        })
    }

    /// Lets app pages queue changes in the shared store.
    pub(super) fn connect_store(&self, store: PackageStore, on_marks_changed: impl Fn() + 'static) {
        *self.store.borrow_mut() = Some(store);
        *self.on_marks_changed.borrow_mut() = Some(Box::new(on_marks_changed));
    }

    pub(super) fn set_packages(&self, packages: &[Package]) {
        *self.available.borrow_mut() = discovered_apps(packages);
        crate::startup::trace(format_args!(
            "Discover inventory indexed: {} available applications",
            self.available.borrow().len()
        ));
    }

    /// The apps in catalogue order. A package has no developer to name, so
    /// its own name takes that line.
    pub(super) fn entries(&self) -> Vec<Entry> {
        self.available
            .borrow()
            .iter()
            .map(|(app, pkg)| Entry {
                name: app.name.clone(),
                developer: pkg.name.clone(),
                summary: pkg.short_desc.clone(),
                category: app.category,
                icon: Icon::Package {
                    package: pkg.name.clone(),
                    desktop: app.desktop,
                },
                offers: vec![Offer {
                    key: OfferKey::System(pkg.name.clone()),
                    installed: pkg.state != PkgState::NotInstalled,
                    chip: status_text(pkg),
                }],
            })
            .collect()
    }

    /// Takes over states and marks from the store; true if any changed.
    pub(super) fn refresh_marks(&self) -> bool {
        let Some(store) = self.store.borrow().clone() else {
            return false;
        };
        let names = self
            .available
            .borrow()
            .iter()
            .map(|(_, pkg)| pkg.name.clone())
            .collect();
        let states = store.states_and_marks_of(&names);
        apply_states(&mut self.available.borrow_mut(), &states)
    }

    /// Fills the page of `package`; false, leaving the page alone, when it is
    /// gone. `refresh` runs after its button changed a mark.
    pub(super) fn fill(
        self: &Rc<Self>,
        page: &AppPage,
        package: &str,
        refresh: Rc<dyn Fn()>,
    ) -> bool {
        let available = self.available.borrow();
        let Some((app, pkg)) = available.iter().find(|(_, pkg)| pkg.name == package) else {
            return false;
        };
        let mut pkg = pkg.clone();
        let store = self.store.borrow();
        if let Some((state, mark)) = store
            .as_ref()
            .and_then(|store| store.state_and_mark(package))
        {
            pkg.state = state;
            pkg.mark = mark;
        }
        page.clear();
        set_package_icon(&page.icon, PAGE_ICON, package, app.desktop, app.category);
        page.name.set_text(&app.name);
        page.developer.set_text(&pkg.name);
        page.set_chip(status_text(&pkg));
        if pkg.mark != PkgMark::None {
            page.set_note(
                "Queued. Review pending changes from the bar below to apply them.",
                false,
            );
        }
        page.summary.set_text(&pkg.short_desc);
        let long = pkg
            .long_desc
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty() && *text != pkg.short_desc);
        page.description.set_visible(long.is_some());
        page.description.set_text(long.unwrap_or_default());

        let (label, class) = match (pkg.mark, pkg.state) {
            (PkgMark::None, PkgState::NotInstalled) => ("Install", Some("suggested-action")),
            (PkgMark::None, PkgState::Upgradable) => ("Update", Some("suggested-action")),
            (PkgMark::None, _) => ("Remove", Some("destructive-action")),
            _ => ("Cancel change", None),
        };
        let primary = page.add_action(label, class, {
            let source = Rc::downgrade(self);
            let package = package.to_string();
            move |button| {
                if let Some(source) = source.upgrade() {
                    source.primary_action(&package, button, refresh.clone());
                }
            }
        });
        let candidate_action = pkg.mark == PkgMark::None
            && matches!(pkg.state, PkgState::NotInstalled | PkgState::Upgradable);
        primary.set_sensitive(
            store
                .as_ref()
                .is_some_and(|store| !candidate_action || store.allows_mark(PkgMark::Install)),
        );
        if removal_blocked(&pkg) {
            primary.set_sensitive(false);
            primary.set_tooltip_text(Some("Essential package — removal disabled"));
        }
        page.add_action("Package details", Some("flat"), {
            let open = self.open.clone();
            let package = package.to_string();
            move |_| {
                if let Some(open) = open.borrow().as_ref() {
                    open(&package);
                }
            }
        });
        for tile in info_tiles(app, &pkg) {
            page.tiles.insert(&tile, -1);
        }
        true
    }

    fn primary_action(self: &Rc<Self>, package: &str, button: &gtk::Button, refresh: Rc<dyn Fn()>) {
        let Some(store) = self.store.borrow().clone() else {
            return;
        };
        let Some((state, mark)) = store.state_and_mark(package) else {
            return;
        };
        let finish = {
            let source = Rc::downgrade(self);
            let store = store.clone();
            let package = package.to_string();
            move |mark: PkgMark| {
                store.set_mark(&package, mark);
                // Refills whichever app is shown now, since a confirmation may
                // finish after navigation; the window's own status-bar refresh
                // that follows then finds nothing left to rebuild.
                refresh();
                if let Some(source) = source.upgrade() {
                    if let Some(callback) = source.on_marks_changed.borrow().as_ref() {
                        callback();
                    }
                }
            }
        };
        let root = button.root().and_downcast::<gtk::Window>();
        match (mark, state) {
            (PkgMark::None, PkgState::NotInstalled) => {
                deps_confirm::confirm_install_deps(
                    root.as_ref(),
                    &store,
                    package,
                    move |proceed| {
                        if proceed {
                            finish(PkgMark::Install);
                        }
                    },
                );
            }
            (PkgMark::None, PkgState::Upgradable) => finish(PkgMark::Upgrade),
            (PkgMark::None, _) => {
                remove_confirm::confirm_remove_impact(
                    root.as_ref(),
                    &store,
                    package,
                    move |proceed| {
                        if proceed {
                            finish(PkgMark::Remove);
                        }
                    },
                );
            }
            _ => finish(PkgMark::None),
        }
    }
}

/// The application's own icon when the theme has one; otherwise its
/// section's symbol, so uninstalled apps still read as distinct.
pub(super) fn set_package_icon(
    image: &gtk::Image,
    size: i32,
    package: &str,
    desktop: &str,
    category: &str,
) {
    clear_icon_tile(image, size);
    let found = super::workflows::application_icon(package);
    if let Some(icon) = found.gicon() {
        image.set_from_gicon(&icon);
        return;
    }
    let stem = desktop.trim_end_matches(".desktop");
    let themed = found
        .icon_name()
        .filter(|name| name != "package-x-generic-symbolic");
    if let Some(name) = themed {
        image.set_icon_name(Some(&name));
    } else if !stem.is_empty()
        && gtk::gdk::Display::default()
            .is_some_and(|display| gtk::IconTheme::for_display(&display).has_icon(stem))
    {
        image.set_icon_name(Some(stem));
    } else {
        let symbol = category_icon(category);
        set_icon_tile(image, size, symbol);
    }
}

fn status_text(pkg: &Package) -> Option<(&'static str, &'static str)> {
    match pkg.mark {
        PkgMark::Install => return Some(("Install queued", "chip-accent")),
        PkgMark::Upgrade => return Some(("Update queued", "chip-accent")),
        PkgMark::Remove | PkgMark::Purge => return Some(("Removal queued", "chip-err")),
        PkgMark::None => {}
    }
    match pkg.state {
        PkgState::NotInstalled => None,
        PkgState::Upgradable => Some(("Update available", "chip-warn")),
        PkgState::OnHold => Some(("Installed · held", "chip-ok")),
        PkgState::Broken => Some(("Broken", "chip-err")),
        PkgState::Installed => Some(("Installed", "chip-ok")),
    }
}

fn info_tiles(app: &DiscoverApp, pkg: &Package) -> Vec<gtk::Box> {
    let version = version_label(pkg);
    let category_icon = category_icon(app.category);
    let mut tiles = vec![
        tile("software-update-available-symbolic", &version, "Version"),
        tile(category_icon, app.category, "Category"),
    ];
    if pkg.download_size > 0 {
        tiles.push(tile(
            "download-only-symbolic",
            &pkg_format_size(pkg.download_size),
            "Download size",
        ));
    }
    if pkg.install_size > 0 {
        tiles.push(tile(
            "drive-harddisk-symbolic",
            &pkg_format_size(pkg.install_size),
            "Installed size",
        ));
    }
    if let Some(repository) = pkg.repository.as_deref().filter(|r| !r.is_empty()) {
        tiles.push(tile(
            "network-server-symbolic",
            crate::backend::repo_names::display_repo(repository),
            "Repository",
        ));
    }
    if !pkg.maintainer.is_empty() {
        let maintainer = pkg
            .maintainer
            .split('<')
            .next()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(&pkg.maintainer);
        tiles.push(tile("system-users-symbolic", maintainer, "Maintainer"));
    }
    tiles
}

fn removal_blocked(pkg: &Package) -> bool {
    pkg.essential
        && pkg.mark == PkgMark::None
        && !matches!(pkg.state, PkgState::NotInstalled | PkgState::Upgradable)
}

/// Copies current states and marks into the catalog entries; true if any changed.
fn apply_states(
    available: &mut [(DiscoverApp, Package)],
    states: &HashMap<String, (PkgState, PkgMark)>,
) -> bool {
    let mut changed = false;
    for (_, pkg) in available.iter_mut() {
        if let Some(&(state, mark)) = states.get(&pkg.name) {
            if (pkg.state, pkg.mark) != (state, mark) {
                (pkg.state, pkg.mark) = (state, mark);
                changed = true;
            }
        }
    }
    changed
}

fn version_label(pkg: &Package) -> String {
    let mut version = match (&pkg.version_installed, &pkg.version_available) {
        (Some(installed), Some(available)) if installed != available => {
            format!("{installed} → {available}")
        }
        (Some(version), _) | (None, Some(version)) => version.clone(),
        (None, None) => "—".into(),
    };
    if pkg.candidate_stale && pkg.version_available.is_some() {
        version.push_str(" · Cached candidate");
    }
    version
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_label_identifies_cached_candidates() {
        let mut pkg = Package {
            version_installed: Some("1".into()),
            version_available: Some("2".into()),
            candidate_stale: true,
            ..Package::default()
        };
        assert_eq!(version_label(&pkg), "1 → 2 · Cached candidate");
        pkg.version_installed = None;
        assert_eq!(version_label(&pkg), "2 · Cached candidate");
        pkg.candidate_stale = false;
        assert_eq!(version_label(&pkg), "2");
        pkg.candidate_stale = true;
        pkg.version_available = None;
        assert_eq!(version_label(&pkg), "—");
    }

    #[test]
    fn essential_apps_allow_updates_and_cancellation_but_not_removal() {
        let mut pkg = Package {
            essential: true,
            state: PkgState::Upgradable,
            ..Package::default()
        };
        assert!(!removal_blocked(&pkg));
        pkg.state = PkgState::Installed;
        assert!(removal_blocked(&pkg));
        pkg.mark = PkgMark::Upgrade;
        assert!(!removal_blocked(&pkg));
        pkg.mark = PkgMark::None;
        pkg.essential = false;
        assert!(!removal_blocked(&pkg));
    }

    #[test]
    fn mark_refresh_reports_only_real_changes() {
        let app = DiscoverApp::from(&crate::ui::catalog::CATALOG[0]);
        let mut available = vec![(
            app,
            Package {
                name: "firefox".into(),
                state: PkgState::Installed,
                ..Package::default()
            },
        )];
        let mut states = HashMap::new();
        states.insert("firefox".to_string(), (PkgState::Installed, PkgMark::None));
        assert!(!apply_states(&mut available, &states));
        states.insert(
            "firefox".to_string(),
            (PkgState::Installed, PkgMark::Remove),
        );
        assert!(apply_states(&mut available, &states));
        assert_eq!(available[0].1.mark, PkgMark::Remove);
        assert!(!apply_states(&mut available, &states));
        assert!(!apply_states(&mut available, &HashMap::new()));
    }
}
