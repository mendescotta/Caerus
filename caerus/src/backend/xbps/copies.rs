// SPDX-License-Identifier: GPL-3.0-or-later
//! Chooses between the copies of a package that several repositories offer.

use super::compare_versions;
use crate::backend::package::{Package, PkgState, RepoCopy};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// The copies of each package that more than one repository offers, in
/// configured order.
pub type RepoCopies = HashMap<String, Vec<RepoCopy>>;

/// What the repositories offer.
#[derive(Default)]
pub struct Offers {
    pub candidates: HashMap<String, Package>,
    pub copies: RepoCopies,
}

impl Offers {
    /// Adds a copy of a package. Like in libxbps the first repository wins,
    /// or the highest version if `highest_wins`, and the first of equals.
    pub fn add(&mut self, package: Package, highest_wins: bool) {
        let Some(current) = self.candidates.get(&package.name) else {
            self.candidates.insert(package.name.clone(), package);
            return;
        };
        self.copies
            .entry(package.name.clone())
            .or_insert_with(|| vec![copy_of(current)])
            .push(copy_of(&package));
        if highest_wins && is_newer(&package, current) {
            self.candidates.insert(package.name.clone(), package);
        }
    }

    /// Every current copy of `name`.
    pub fn copies_of(&self, name: &str) -> Vec<RepoCopy> {
        if let Some(copies) = self.copies.get(name) {
            return copies.clone();
        }
        self.candidates
            .get(name)
            .filter(|package| !package.candidate_stale)
            .filter(|package| package.repository.is_some() && package.version_available.is_some())
            .map(copy_of)
            .into_iter()
            .collect()
    }

    /// Brings back what the `failed` repositories offered at the last load,
    /// marked as stale, unless another repository offers it now.
    pub fn restore_stale(&mut self, last: &Self, failed: &HashSet<String>) {
        for (name, old) in &last.candidates {
            let lost = old
                .repository
                .as_ref()
                .is_some_and(|uri| failed.contains(uri));
            if lost && !self.candidates.contains_key(name) {
                let mut stale = old.clone();
                stale.candidate_stale = true;
                self.candidates.insert(name.clone(), stale);
            }
        }
    }
}

fn copy_of(package: &Package) -> RepoCopy {
    RepoCopy {
        repository: package.repository.clone().unwrap_or_default(),
        version: package.version_available.clone().unwrap_or_default(),
    }
}

fn is_newer(package: &Package, current: &Package) -> bool {
    let version = package.version_available.as_deref().unwrap_or_default();
    let current = current.version_available.as_deref();
    current.is_none_or(|current| compare_versions(version, current) == Ordering::Greater)
}

/// Limits a package locked to a repository to the copy there, as libxbps does.
/// Without a copy there the package has no candidate.
pub fn apply_repository_lock(package: &mut Package, copies: &[RepoCopy]) {
    if !package.is_repolocked || package.candidate_stale {
        return;
    }
    let Some(locked) = package.repository.as_deref() else {
        return;
    };
    let copy = copies.iter().find(|copy| copy.repository == locked);
    package.version_available = copy.map(|copy| copy.version.clone());
    if matches!(package.state, PkgState::Installed | PkgState::Upgradable) {
        package.state = state_by_version(package);
    }
}

/// The state of an installed package that is neither held nor broken.
pub fn state_by_version(package: &Package) -> PkgState {
    if package.has_newer_available_version() {
        PkgState::Upgradable
    } else {
        PkgState::Installed
    }
}
