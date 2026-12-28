// SPDX-License-Identifier: GPL-3.0-or-later
//! The buttons of the details pane, and which of them a package gets.
use super::{ActionRequestedCbs, Inner};
use crate::backend::package::{Package, PkgMark, PkgState};
use crate::ui::{deps_confirm, remove_confirm};
use gtk::prelude::*;
use std::rc::Rc;

pub(super) struct Actions {
    /// Install, remove and so on.
    pub(super) main_row: gtk::Box,
    install: gtk::Button,
    upgrade: gtk::Button,
    remove: gtk::Button,
    purge: gtk::Button,
    unmark: gtk::Button,
    /// Icon buttons, all for installed XBPS packages.
    pub(super) icon_row: gtk::Box,
    hold: Toggle,
    repolock: Toggle,
    pub(super) automatic: Toggle,
    reinstall: gtk::Button,
    reconfigure: gtk::Button,
}

/// An icon button with a dot that tells whether it is on.
pub(super) struct Toggle {
    pub(super) root: gtk::Overlay,
    button: gtk::Button,
    dot: gtk::Box,
}

impl Toggle {
    fn new(icon: &str, name: &str) -> Self {
        let button = icon_button(icon, name);
        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("state-dot");
        dot.add_css_class("off");
        dot.set_halign(gtk::Align::End);
        dot.set_valign(gtk::Align::Start);
        dot.set_can_target(false);
        let root = gtk::Overlay::new();
        root.set_child(Some(&button));
        root.add_overlay(&dot);
        root.set_visible(false);
        Self { root, button, dot }
    }

    /// `action` is what a click does now.
    pub(super) fn show(&self, on: bool, action: &str, tooltip: &str) {
        self.dot.remove_css_class(if on { "off" } else { "on" });
        self.dot.add_css_class(if on { "on" } else { "off" });
        self.button
            .update_property(&[gtk::accessible::Property::Label(action)]);
        self.button.set_tooltip_text(Some(tooltip));
    }
}

fn icon_button(icon: &str, name: &str) -> gtk::Button {
    let image = gtk::Image::from_icon_name(icon);
    image.set_pixel_size(16);
    let button = gtk::Button::new();
    button.set_child(Some(&image));
    button.update_property(&[gtk::accessible::Property::Label(name)]);
    button
}

fn text_button(label: &str, class: Option<&str>) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_visible(false);
    if let Some(class) = class {
        button.add_css_class(class);
    }
    button
}

impl Actions {
    pub(super) fn new() -> Self {
        let install = text_button("Install", Some("suggested-action"));
        let upgrade = text_button("Upgrade", Some("suggested-action"));
        let remove = text_button("Remove", Some("destructive-action"));
        let purge = text_button("Purge", Some("destructive-action"));
        let unmark = text_button("Unmark", None);
        let main_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        main_row.set_margin_top(12);
        for button in [&install, &upgrade, &remove, &purge, &unmark] {
            main_row.append(button);
        }

        let hold = Toggle::new("hold-symbolic", "Hold / release version");
        let repolock = Toggle::new("repo-lock-symbolic", "Lock / unlock repository");
        let automatic = Toggle::new("mark-manual-symbolic", "Automatic / manual install");
        let reinstall = icon_button("reinstall-symbolic", "Reinstall");
        reinstall.set_tooltip_text(Some(
            "Force re-installation, overwriting any locally-modified files",
        ));
        let reconfigure = icon_button("applications-utilities-symbolic", "Reconfigure");
        reconfigure.set_tooltip_text(Some("Re-run this package's post-install configuration"));
        reinstall.set_visible(false);
        reconfigure.set_visible(false);
        let icon_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        icon_row.add_css_class("actions-secondary");
        icon_row.set_margin_top(10);
        icon_row.append(&hold.root);
        icon_row.append(&repolock.root);
        icon_row.append(&automatic.root);
        icon_row.append(&reinstall);
        icon_row.append(&reconfigure);
        Self {
            main_row,
            install,
            upgrade,
            remove,
            purge,
            unmark,
            icon_row,
            hold,
            repolock,
            automatic,
            reinstall,
            reconfigure,
        }
    }

    /// `can_install` is false while the repositories are not fully known.
    fn show(&self, pkg: Option<&Package>, can_install: bool) {
        self.main_row.set_visible(pkg.is_some());
        let installed = pkg.is_some_and(|p| p.state != PkgState::NotInstalled);
        let for_xbps = installed && !cfg!(feature = "apk");
        self.hold.root.set_visible(for_xbps);
        self.repolock.root.set_visible(for_xbps);
        self.reinstall.set_visible(for_xbps);
        self.reconfigure.set_visible(for_xbps);
        self.icon_row.set_visible(for_xbps);
        if pkg.is_none() {
            self.automatic.root.set_visible(false);
        }
        self.show_main_buttons(pkg);

        let Some(pkg) = pkg else { return };
        self.install.set_sensitive(can_install);
        self.upgrade.set_sensitive(can_install);
        self.reinstall.set_sensitive(can_install);
        self.show_removal(pkg.essential);
        if pkg.state == PkgState::OnHold {
            self.hold.show(
                true,
                "Release version hold",
                "Release Hold — allow upgrades again",
            );
        } else {
            self.hold.show(
                false,
                "Hold version",
                "Hold — pin this package's version, excluding it from upgrades",
            );
        }
        if pkg.is_repolocked {
            self.repolock.show(
                true,
                "Unlock repository",
                "Release Repo-Lock — allow upgrades from any enabled repository again",
            );
        } else {
            self.repolock.show(
                false,
                "Lock repository",
                "Repo-Lock — only ever upgrade this package from the repository it's \
                 currently installed from",
            );
        }
    }

    fn show_main_buttons(&self, pkg: Option<&Package>) {
        let marked = pkg.is_some_and(|p| p.mark != PkgMark::None);
        let state = pkg.filter(|_| !marked).map(|p| p.state);
        let removable = state.is_some_and(|state| state != PkgState::NotInstalled);
        let buttons = [
            (&self.install, state == Some(PkgState::NotInstalled)),
            (&self.upgrade, state == Some(PkgState::Upgradable)),
            (&self.remove, removable),
            (&self.purge, removable && !cfg!(feature = "apk")),
            (&self.unmark, marked),
        ];
        // Hiding comes first, so that a hidden button does not hand the focus
        // to one that only just appeared.
        for wanted in [false, true] {
            for (button, _) in buttons.iter().filter(|(_, visible)| *visible == wanted) {
                button.set_visible(wanted);
            }
        }
    }

    fn show_removal(&self, essential: bool) {
        self.remove.set_sensitive(!essential);
        self.remove.set_tooltip_text(if essential {
            Some("Essential package — removal disabled")
        } else if cfg!(feature = "apk") {
            Some("APK removes this package's world constraint; it may remain installed if another package requires it")
        } else {
            None
        });
        self.purge.set_sensitive(!essential);
        self.purge.set_tooltip_text(Some(if essential {
            "Essential package — purge disabled"
        } else {
            "Remove this package and dependencies left unused; configuration files follow XBPS rules"
        }));
    }
}

/// Shows the buttons for `pkg`, or for the current package as it is now.
pub(super) fn update(inner: &Inner, pkg: Option<&Package>) {
    let current = if pkg.is_none() {
        current_package(inner)
    } else {
        None
    };
    let can_install = inner.store.allows_mark(PkgMark::Install);
    inner.actions.show(pkg.or(current.as_ref()), can_install);
}

fn current_package(inner: &Inner) -> Option<Package> {
    let name = inner.current_pkgname.borrow().clone()?;
    let list = inner.store.list();
    (0..list.n_items())
        .filter_map(|i| crate::backend::package_store::package_obj_at(&list, i))
        .find(|object| object.name() == name)
        .map(|object| object.pkg().clone())
}

fn set_mark(inner: &Inner, name: &str, mark: PkgMark) {
    inner.store.set_mark(name, mark);
    update(inner, None);
    for f in inner.on_mark_changed.borrow().iter() {
        f();
    }
}

pub(super) fn wire(inner: &Rc<Inner>) {
    let actions = &inner.actions;
    on_click(inner, &actions.install, |inner, name| {
        let root = inner.widget.root().and_downcast::<gtk::Window>();
        let (pane, package) = (inner.clone(), name.to_string());
        deps_confirm::confirm_install_deps(root.as_ref(), &inner.store, name, move |proceed| {
            if proceed {
                set_mark(&pane, &package, PkgMark::Install);
            }
        });
    });
    for (button, mark) in [
        (&actions.remove, PkgMark::Remove),
        (&actions.purge, PkgMark::Purge),
    ] {
        on_click(inner, button, move |inner, name| {
            let root = inner.widget.root().and_downcast::<gtk::Window>();
            let (pane, package) = (inner.clone(), name.to_string());
            remove_confirm::confirm_remove_impact(
                root.as_ref(),
                &inner.store,
                name,
                move |proceed| {
                    if proceed {
                        set_mark(&pane, &package, mark);
                    }
                },
            );
        });
    }
    for (button, mark) in [
        (&actions.upgrade, PkgMark::Upgrade),
        (&actions.unmark, PkgMark::None),
    ] {
        on_click(inner, button, move |inner, name| {
            set_mark(inner, name, mark);
        });
    }

    on_click(inner, &actions.hold.button, |inner, _| {
        if let Some(pkg) = current_package(inner) {
            for f in inner.on_hold_requested.borrow().iter() {
                f(pkg.name.clone(), pkg.state != PkgState::OnHold);
            }
        }
    });
    on_click(inner, &actions.repolock.button, |inner, _| {
        if let Some(pkg) = current_package(inner) {
            for f in inner.on_repolock_requested.borrow().iter() {
                f(pkg.name.clone(), !pkg.is_repolocked);
            }
        }
    });
    on_click(inner, &actions.automatic.button, |inner, name| {
        let automatic = inner.current_automatic.get().unwrap_or(false);
        for f in inner.on_automatic_requested.borrow().iter() {
            f(name.to_string(), !automatic);
        }
    });
    let request = |requested: &ActionRequestedCbs, name: &str| {
        for f in requested.borrow().iter() {
            f(name.to_string());
        }
    };
    on_click(inner, &actions.reinstall, move |inner, name| {
        request(&inner.on_reinstall_requested, name);
    });
    on_click(inner, &actions.reconfigure, move |inner, name| {
        request(&inner.on_reconfigure_requested, name);
    });
}

/// Runs `action` with the name of the package shown.
fn on_click(inner: &Rc<Inner>, button: &gtk::Button, action: impl Fn(&Rc<Inner>, &str) + 'static) {
    let inner = inner.clone();
    button.connect_clicked(move |_| {
        let name = inner.current_pkgname.borrow().clone();
        if let Some(name) = name {
            action(&inner, &name);
        }
    });
}
