// SPDX-License-Identifier: GPL-3.0-or-later
//! Which packages the user marked for a transaction.
use super::{package_obj_at, PackageStore};
use crate::backend::package::{PackageObject, PkgMark, PkgState};
use gio::prelude::*;

pub(super) fn mark_is_valid_for_state(mark: PkgMark, state: PkgState) -> bool {
    match mark {
        PkgMark::None => true,
        PkgMark::Install => state == PkgState::NotInstalled,
        PkgMark::Upgrade => state == PkgState::Upgradable,
        PkgMark::Remove | PkgMark::Purge => matches!(
            state,
            PkgState::Installed | PkgState::Upgradable | PkgState::OnHold | PkgState::Broken
        ),
    }
}

impl PackageStore {
    pub fn allows_mark(&self, mark: PkgMark) -> bool {
        !matches!(mark, PkgMark::Install | PkgMark::Upgrade)
            || self.inner.candidate_warning.borrow().is_none()
    }

    pub fn count_marked(&self) -> u32 {
        let mut c = 0;
        self.for_each(|o| {
            if o.pkg().mark != PkgMark::None {
                c += 1;
            }
        });
        c
    }

    pub fn set_mark(&self, pkgname: &str, mark: PkgMark) {
        if !self.allows_mark(mark) {
            return;
        }
        let n = self.inner.list.n_items();
        for i in 0..n {
            if let Some(obj_ref) = package_obj_at(&self.inner.list, i) {
                if obj_ref.name() == pkgname {
                    let mut pkg = obj_ref.pkg().clone();
                    // The package may have changed while a dialog was open.
                    if !mark_is_valid_for_state(mark, pkg.state) {
                        return;
                    }
                    pkg.mark = mark;
                    self.inner.list.splice(i, 1, &[PackageObject::new(pkg)]);
                    return;
                }
            }
        }
        eprintln!(
            "caerus: set_mark({pkgname:?}, {mark:?}) found no matching package — likely a \
             virtual/provides-based dependency name rather than a real package"
        );
    }

    pub fn set_marks(&self, pkgnames: &std::collections::HashSet<String>, mark: PkgMark) {
        if pkgnames.is_empty() || !self.allows_mark(mark) {
            return;
        }
        let n = self.inner.list.n_items();
        for i in 0..n {
            if let Some(obj_ref) = package_obj_at(&self.inner.list, i) {
                if pkgnames.contains(&obj_ref.name()) {
                    let mut pkg = obj_ref.pkg().clone();
                    if !mark_is_valid_for_state(mark, pkg.state) {
                        continue;
                    }
                    pkg.mark = mark;
                    self.inner.list.splice(i, 1, &[PackageObject::new(pkg)]);
                }
            }
        }
    }

    pub fn marked_names(&self, mark: PkgMark) -> Vec<String> {
        let mut out = Vec::new();
        self.for_each(|o| {
            if o.pkg().mark == mark {
                out.push(o.name());
            }
        });
        out
    }

    pub fn clear_all_marks(&self) {
        let n = self.inner.list.n_items();
        for i in 0..n {
            if let Some(obj_ref) = package_obj_at(&self.inner.list, i) {
                if obj_ref.pkg().mark != PkgMark::None {
                    let mut pkg = obj_ref.pkg().clone();
                    pkg.mark = PkgMark::None;
                    self.inner.list.splice(i, 1, &[PackageObject::new(pkg)]);
                }
            }
        }
    }
}
