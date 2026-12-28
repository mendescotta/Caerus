// SPDX-License-Identifier: GPL-3.0-or-later
//! Marking packages for a change: the checkbox, the double-click, the context
//! menu, and the questions asked before a mark is set.
use super::Inner;
use crate::backend::package::{Package, PackageObject, PkgMark, PkgState};
use crate::ui::{deps_confirm, remove_confirm};
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;

/// Double-click / Enter: the 0.7 Synaptic-style toggle.
pub(super) fn toggle_mark(root: Option<gtk::Window>, inner: &Rc<Inner>, obj: &PackageObject) {
    let (name, state, mark, essential) = {
        let p = obj.pkg();
        (p.name.clone(), p.state, p.mark, p.essential)
    };

    if mark != PkgMark::None {
        set_mark_and_notify(inner, &name, PkgMark::None);
        return;
    }

    match state {
        PkgState::NotInstalled => request_install_with_confirm(root, inner, &name, |_| {}),
        PkgState::Upgradable => set_mark_and_notify(inner, &name, PkgMark::Upgrade),
        _ if !essential => request_removal_choice(root, inner, &name, |_| {}),
        _ => {}
    }
}

/// Remove, purge (both queued) or force-remove (immediate, via the window).
/// `on_result` reports whether a mark was set.
fn request_removal_choice(
    root: Option<gtk::Window>,
    inner: &Rc<Inner>,
    pkgname: &str,
    on_result: impl Fn(bool) + 'static,
) {
    if cfg!(feature = "apk") {
        request_remove_with_confirm(root, inner, pkgname, PkgMark::Remove, on_result);
        return;
    }
    let on_result: Rc<dyn Fn(bool)> = Rc::new(on_result);
    let inner = inner.clone();
    let name = pkgname.to_string();
    let parent = root.clone();
    remove_confirm::choose_removal(root.as_ref(), pkgname, move |choice| match choice {
        Some(remove_confirm::RemovalChoice::Remove) => {
            request_remove_with_confirm(parent.clone(), &inner, &name, PkgMark::Remove, {
                let on_result = on_result.clone();
                move |ok| on_result(ok)
            });
        }
        Some(remove_confirm::RemovalChoice::Purge) => {
            request_remove_with_confirm(parent.clone(), &inner, &name, PkgMark::Purge, {
                let on_result = on_result.clone();
                move |ok| on_result(ok)
            });
        }
        Some(remove_confirm::RemovalChoice::Force) => {
            on_result(false);
            for cb in inner.on_force_remove.borrow().iter() {
                cb(vec![name.clone()]);
            }
        }
        None => on_result(false),
    });
}

fn set_mark_and_notify(inner: &Rc<Inner>, pkgname: &str, mark: PkgMark) {
    inner.store.set_mark(pkgname, mark);
    for f in inner.on_marks_changed.borrow().iter() {
        f();
    }
}

fn request_install_with_confirm(
    root: Option<gtk::Window>,
    inner: &Rc<Inner>,
    pkgname: &str,
    on_result: impl Fn(bool) + 'static,
) {
    if !inner.store.allows_mark(PkgMark::Install) {
        on_result(false);
        return;
    }
    let inner = inner.clone();
    let name = pkgname.to_string();
    let store = inner.store.clone();
    deps_confirm::confirm_install_deps(root.as_ref(), &store, pkgname, move |proceed| {
        if proceed {
            set_mark_and_notify(&inner, &name, PkgMark::Install);
        }
        on_result(proceed);
    });
}

pub(super) fn request_remove_with_confirm(
    root: Option<gtk::Window>,
    inner: &Rc<Inner>,
    pkgname: &str,
    mark: PkgMark,
    on_result: impl Fn(bool) + 'static,
) {
    let inner = inner.clone();
    let name = pkgname.to_string();
    let store = inner.store.clone();
    remove_confirm::confirm_remove_impact(root.as_ref(), &store, pkgname, move |proceed| {
        if proceed {
            set_mark_and_notify(&inner, &name, mark);
        }
        on_result(proceed);
    });
}

pub(super) fn mark_applies_to(pkg: &Package, mark: PkgMark) -> bool {
    match mark {
        PkgMark::Install => pkg.state == PkgState::NotInstalled && pkg.mark == PkgMark::None,
        PkgMark::Upgrade => pkg.state == PkgState::Upgradable && pkg.mark == PkgMark::None,
        PkgMark::Purge if cfg!(feature = "apk") => false,
        PkgMark::Remove | PkgMark::Purge => {
            pkg.state != PkgState::NotInstalled && pkg.mark == PkgMark::None && !pkg.essential
        }
        PkgMark::None => pkg.mark != PkgMark::None,
    }
}

fn context_menu_items(pkgs: &[Package]) -> Vec<(String, PkgMark)> {
    let multi = pkgs.len() > 1;
    let mut items = Vec::new();
    for mark in [
        PkgMark::Install,
        PkgMark::Upgrade,
        PkgMark::Remove,
        PkgMark::Purge,
        PkgMark::None,
    ] {
        let n = pkgs.iter().filter(|p| mark_applies_to(p, mark)).count();
        if n == 0 {
            continue;
        }
        let label = match (mark, multi) {
            (PkgMark::Install, false) => "Mark for Installation".to_string(),
            (PkgMark::Install, true) => format!("Mark {n} for Installation"),
            (PkgMark::Upgrade, false) => "Mark for Upgrade".to_string(),
            (PkgMark::Upgrade, true) => format!("Mark {n} for Upgrade"),
            (PkgMark::Remove, false) => "Mark for Removal".to_string(),
            (PkgMark::Remove, true) => format!("Mark {n} for Removal"),
            (PkgMark::Purge, false) => "Mark for Purge".to_string(),
            (PkgMark::Purge, true) => format!("Mark {n} for Purge"),
            (_, false) => "Unmark".to_string(),
            (_, true) => format!("Unmark {n}"),
        };
        items.push((label, mark));
    }
    items
}

pub(super) fn request_bulk_remove_with_confirm(
    root: Option<gtk::Window>,
    inner: &Rc<Inner>,
    pkgs: &[Package],
    mark: PkgMark,
) {
    let names: Vec<String> = pkgs
        .iter()
        .filter(|p| mark_applies_to(p, mark))
        .map(|p| p.name.clone())
        .collect();
    if names.is_empty() {
        return;
    }
    let inner = inner.clone();
    let pkgs = pkgs.to_vec();
    let store = inner.store.clone();
    remove_confirm::confirm_bulk_remove_impact(root.as_ref(), &store, names, move |proceed| {
        if proceed {
            apply_bulk_mark(&inner, &pkgs, mark);
        }
    });
}

fn apply_bulk_mark(inner: &Rc<Inner>, pkgs: &[Package], mark: PkgMark) {
    let names: std::collections::HashSet<String> = pkgs
        .iter()
        .filter(|p| mark_applies_to(p, mark))
        .map(|p| p.name.clone())
        .collect();
    inner.store.set_marks(&names, mark);
    for f in inner.on_marks_changed.borrow().iter() {
        f();
    }
}

pub(super) fn show_context_menu(
    widget: &gtk::Widget,
    x: f64,
    y: f64,
    inner: &Rc<Inner>,
    selected: Vec<Package>,
) {
    if selected.is_empty() {
        return;
    }
    let mut items = context_menu_items(&selected);
    items.retain(|(_, mark)| inner.store.allows_mark(*mark));
    if items.is_empty() {
        return;
    }

    let popover = gtk::Popover::new();
    popover.set_parent(widget);
    popover.set_has_arrow(true);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popover.connect_closed(gtk::prelude::WidgetExt::unparent);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.set_margin_start(4);
    vbox.set_margin_end(4);
    vbox.set_margin_top(4);
    vbox.set_margin_bottom(4);

    let root = widget.root().and_downcast::<gtk::Window>();
    let selected = Rc::new(selected);
    for (label, mark) in items {
        let btn = gtk::Button::with_label(&label);
        btn.set_has_frame(false);
        if let Some(l) = btn.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }

        let inner = inner.clone();
        let root = root.clone();
        let selected = selected.clone();
        let popover_weak = popover.downgrade();
        btn.connect_clicked(move |_| {
            if let Some(p) = popover_weak.upgrade() {
                p.popdown();
            }
            if selected.len() == 1 {
                let name = selected[0].name.clone();
                match mark {
                    PkgMark::Install => {
                        request_install_with_confirm(root.clone(), &inner, &name, |_| {});
                    }
                    PkgMark::Remove | PkgMark::Purge => {
                        request_remove_with_confirm(root.clone(), &inner, &name, mark, |_| {});
                    }
                    _ => set_mark_and_notify(&inner, &name, mark),
                }
            } else {
                match mark {
                    PkgMark::Remove | PkgMark::Purge => {
                        request_bulk_remove_with_confirm(root.clone(), &inner, &selected, mark);
                    }
                    _ => apply_bulk_mark(&inner, &selected, mark),
                }
            }
        });
        vbox.append(&btn);
    }

    popover.set_child(Some(&vbox));
    popover.popup();
}

/// Puts a checkbox back in step with its package's mark after a cancelled
/// confirmation — but only if its row still shows that package. Rows are
/// recycled while a dialog is open; a checkbox now showing another
/// package must keep that package's state.
fn revert_checkbox_if_still_bound(
    li_weak: &glib::object::WeakRef<gtk::ListItem>,
    obj_weak: &glib::object::WeakRef<PackageObject>,
    cb_weak: &glib::object::WeakRef<gtk::CheckButton>,
) {
    let (Some(li), Some(obj), Some(cb)) =
        (li_weak.upgrade(), obj_weak.upgrade(), cb_weak.upgrade())
    else {
        return;
    };
    if li.item().as_ref() != Some(obj.upcast_ref::<glib::Object>()) {
        return;
    }
    // Matching the model's mark is a change the toggle handler ignores,
    // so no mark action is dispatched.
    cb.set_active(obj.pkg().mark != PkgMark::None);
}

pub(super) fn on_checkbox_toggled(
    cb: &gtk::CheckButton,
    li: &glib::object::WeakRef<gtk::ListItem>,
    obj: &PackageObject,
    inner: &Rc<Inner>,
) {
    let (name, state, active) = {
        let p = obj.pkg();
        (p.name.clone(), p.state, cb.is_active())
    };

    if !active {
        set_mark_and_notify(inner, &name, PkgMark::None);
        return;
    }

    if state == PkgState::Upgradable {
        if inner.store.allows_mark(PkgMark::Upgrade) {
            set_mark_and_notify(inner, &name, PkgMark::Upgrade);
        } else {
            cb.set_active(false);
        }
        return;
    }

    let root = cb.root().and_downcast::<gtk::Window>();
    let li_weak = li.clone();
    let obj_weak = glib::object::ObjectExt::downgrade(obj);
    let cb_weak = glib::object::ObjectExt::downgrade(cb);
    let on_result = move |proceed: bool| {
        if !proceed {
            revert_checkbox_if_still_bound(&li_weak, &obj_weak, &cb_weak);
        }
    };
    if state == PkgState::NotInstalled {
        request_install_with_confirm(root, inner, &name, on_result);
    } else {
        request_removal_choice(root, inner, &name, on_result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg(name: &str, state: PkgState, mark: PkgMark, essential: bool) -> Package {
        Package {
            name: name.to_string(),
            state,
            mark,
            essential,
            ..Default::default()
        }
    }

    #[test]
    fn install_applies_only_to_unmarked_not_installed() {
        let p = pkg("a", PkgState::NotInstalled, PkgMark::None, false);
        assert!(mark_applies_to(&p, PkgMark::Install));
        let installed = pkg("a", PkgState::Installed, PkgMark::None, false);
        assert!(!mark_applies_to(&installed, PkgMark::Install));
        let already = pkg("a", PkgState::NotInstalled, PkgMark::Install, false);
        assert!(!mark_applies_to(&already, PkgMark::Install));
    }

    #[test]
    fn upgrade_applies_only_to_unmarked_upgradable() {
        assert!(mark_applies_to(
            &pkg("a", PkgState::Upgradable, PkgMark::None, false),
            PkgMark::Upgrade
        ));
        assert!(!mark_applies_to(
            &pkg("a", PkgState::Installed, PkgMark::None, false),
            PkgMark::Upgrade
        ));
        assert!(!mark_applies_to(
            &pkg("a", PkgState::Upgradable, PkgMark::Upgrade, false),
            PkgMark::Upgrade
        ));
    }

    #[test]
    fn remove_and_purge_spare_essential_and_not_installed() {
        let marks = if cfg!(feature = "apk") {
            vec![PkgMark::Remove]
        } else {
            vec![PkgMark::Remove, PkgMark::Purge]
        };
        for mark in marks {
            assert!(mark_applies_to(
                &pkg("a", PkgState::Installed, PkgMark::None, false),
                mark
            ));
            for state in [PkgState::Upgradable, PkgState::OnHold, PkgState::Broken] {
                assert!(mark_applies_to(
                    &pkg("a", state, PkgMark::None, false),
                    mark
                ));
            }
            assert!(!mark_applies_to(
                &pkg("a", PkgState::NotInstalled, PkgMark::None, false),
                mark
            ));
            assert!(!mark_applies_to(
                &pkg("a", PkgState::Installed, PkgMark::None, true),
                mark
            ));
            assert!(!mark_applies_to(
                &pkg("a", PkgState::Installed, PkgMark::Remove, false),
                mark
            ));
        }
    }

    #[test]
    fn unmark_applies_only_to_marked() {
        assert!(mark_applies_to(
            &pkg("a", PkgState::Installed, PkgMark::Remove, false),
            PkgMark::None
        ));
        assert!(!mark_applies_to(
            &pkg("a", PkgState::Installed, PkgMark::None, false),
            PkgMark::None
        ));
    }

    #[test]
    fn single_selection_menu_uses_singular_labels() {
        let items = context_menu_items(&[pkg("a", PkgState::Installed, PkgMark::None, false)]);
        let labels: Vec<&str> = items.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            if cfg!(feature = "apk") {
                vec!["Mark for Removal"]
            } else {
                vec!["Mark for Removal", "Mark for Purge"]
            }
        );
    }

    #[test]
    fn multi_selection_menu_counts_only_applicable_packages() {
        let sel = [
            pkg("a", PkgState::NotInstalled, PkgMark::None, false),
            pkg("b", PkgState::NotInstalled, PkgMark::None, false),
            pkg("c", PkgState::Installed, PkgMark::None, false),
        ];
        let items = context_menu_items(&sel);
        let labels: Vec<&str> = items.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            if cfg!(feature = "apk") {
                vec!["Mark 2 for Installation", "Mark 1 for Removal"]
            } else {
                vec![
                    "Mark 2 for Installation",
                    "Mark 1 for Removal",
                    "Mark 1 for Purge",
                ]
            }
        );
    }

    #[test]
    fn menu_omits_marks_that_apply_to_nothing() {
        let items = context_menu_items(&[pkg("a", PkgState::Installed, PkgMark::None, true)]);
        assert!(items.is_empty());

        let items = context_menu_items(&[
            pkg("a", PkgState::Installed, PkgMark::Remove, false),
            pkg("b", PkgState::NotInstalled, PkgMark::Install, false),
        ]);
        let labels: Vec<&str> = items.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(labels, ["Unmark 2"]);
    }
}
