// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers questions about single packages.

use super::inventory::Inventory;
use crate::backend::package::{PackageExtraInfo, PkgState};
use caerus_xbps::{dependency_name, package_name, Handle, Object};
use std::collections::{HashMap, HashSet};

/// The packages that `name` needs.
pub fn needs(handle: &Handle, name: &str) -> Option<Vec<String>> {
    let package = handle
        .installed_package(name)
        .or_else(|| handle.available_package(name))?;
    let bare = |pattern: String| dependency_name(&pattern).unwrap_or(pattern);
    let names = package.texts_at(c"run_depends");
    filled(names.into_iter().map(bare).collect())
}

/// The installed packages that need `name`.
pub fn needed_by(handle: &Handle, name: &str) -> Option<Vec<String>> {
    let bare = |package: String| package_name(&package).unwrap_or(package);
    let packages = handle.dependents(name)?.items();
    filled(packages.iter().filter_map(Object::text).map(bare).collect())
}

/// All installed packages that need one of `names`, directly or not, each with
/// the package that led to it.
pub fn all_needed_by(handle: &Handle, names: &[String]) -> Option<Vec<(String, String)>> {
    let mut seen: HashSet<String> = names.iter().cloned().collect();
    let mut open = names.to_vec();
    let mut found = Vec::new();
    while let Some(current) = open.pop() {
        for name in needed_by(handle, &current).unwrap_or_default() {
            if seen.insert(name.clone()) {
                found.push((name.clone(), current.clone()));
                open.push(name);
            }
        }
    }
    filled(found)
}

/// All packages that `name` needs, directly or not, and that are not installed.
pub fn missing(
    handle: &Handle,
    name: &str,
    states: &HashMap<String, PkgState>,
) -> Option<Vec<String>> {
    let mut seen = HashSet::from([name.to_owned()]);
    let mut open = vec![name.to_owned()];
    let mut found = Vec::new();
    while let Some(current) = open.pop() {
        for name in needs(handle, &current).unwrap_or_default() {
            let state = states.get(&name).copied().unwrap_or_default();
            if seen.insert(name.clone()) && state == PkgState::NotInstalled {
                found.push(name.clone());
                open.push(name);
            }
        }
    }
    filled(found)
}

/// The files, links and folders of an installed package.
pub fn files(handle: &Handle, name: &str) -> Option<Vec<String>> {
    let list = handle.package_files(name)?;
    let mut paths = Vec::new();
    for entry in list.items_at(c"files") {
        paths.extend(entry.text_at(c"file"));
    }
    for entry in list.items_at(c"links") {
        if let Some(file) = entry.text_at(c"file") {
            let target = entry.text_at(c"target").unwrap_or_else(|| "?".to_owned());
            paths.push(format!("{file} -> {target}"));
        }
    }
    for entry in list.items_at(c"dirs") {
        paths.extend(entry.text_at(c"file").map(|folder| format!("{folder}/")));
    }
    filled(paths)
}

pub fn extra_info(handle: &Handle, name: &str, last: &Inventory) -> Option<PackageExtraInfo> {
    let installed = handle.installed_package(name);
    let is_installed = installed.is_some();
    let package = installed.or_else(|| handle.available_package(name))?;
    let repository = package.text_at(c"repository");
    let automatic = package.flag(c"automatic-install").filter(|_| is_installed);
    Some(PackageExtraInfo {
        homepage: package.text_at(c"homepage"),
        license: package.text_at(c"license"),
        installed_from: repository.clone().filter(|_| is_installed),
        repository,
        installed: is_installed,
        repo_copies: last.copies_of(name),
        install_date: package.text_at(c"install-date").filter(|_| is_installed),
        apk_world_root: None,
        automatic_install: automatic.unwrap_or_default(),
        has_automatic_install: automatic.is_some(),
        download_size: package.number(c"filename-size").unwrap_or_default(),
        provides: package.texts_at(c"provides"),
        conflicts: package.texts_at(c"conflicts"),
        replaces: package.texts_at(c"replaces"),
        shlib_requires: package.texts_at(c"shlib-requires"),
        shlib_provides: package.texts_at(c"shlib-provides"),
    })
}

fn filled<T>(list: Vec<T>) -> Option<Vec<T>> {
    (!list.is_empty()).then_some(list)
}
