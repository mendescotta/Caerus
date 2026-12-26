// SPDX-License-Identifier: GPL-3.0-or-later
//! Lists every package that is installed or that a repository offers.

use super::copies::{self, Offers};
use crate::backend::package::{Package, PkgState};
use crate::backend::package_store::LoadResult;
use crate::startup;
use caerus_xbps::{Handle, Object};
use std::collections::{HashMap, HashSet};
use std::io::{self, ErrorKind};

/// What the repositories offered at the last load.
pub type Inventory = Offers;

pub fn load(handle: &Handle, last: &mut Inventory) -> LoadResult {
    let (offers, warning) = read_offers(handle, last);
    let mut packages = offers.candidates.clone();
    startup::trace(format_args!(
        "repositories read: {} package names",
        packages.len()
    ));
    // Without the installed packages every row would show as not installed.
    if let Err(error) = add_installed(handle, &mut packages) {
        return LoadResult::Err(format!(
            "could not read the installed-package database: {error}"
        ));
    }
    for package in packages
        .values_mut()
        .filter(|package| package.is_repolocked)
    {
        copies::apply_repository_lock(package, &offers.copies_of(&package.name));
    }
    startup::trace("installed package metadata read");
    for orphan in handle.orphans() {
        let name = orphan.text_at(c"pkgname").unwrap_or_default();
        if let Some(package) = packages.get_mut(&name) {
            package.is_orphan = true;
        }
    }

    *last = offers;
    let packages = packages.into_values().collect();
    match warning {
        Some(warning) => LoadResult::Partial(packages, warning),
        None => LoadResult::Ok(packages),
    }
}

/// Reads all repositories, and says which of them could not be read.
fn read_offers(handle: &Handle, last: &Inventory) -> (Offers, Option<String>) {
    // Read first: libxbps forgets a repository that it cannot open.
    let mut failed: HashSet<String> = handle.configured_repositories().into_iter().collect();
    let highest_wins = handle.prefers_highest_version();
    let (repositories, end) = handle.repositories();
    let mut offers = Offers::default();
    for repository in repositories {
        failed.remove(&repository.uri);
        for (name, entry) in repository.packages.entries() {
            if !name.is_empty() {
                offers.add(offered_package(name, &entry, &repository.uri), highest_wins);
            }
        }
    }
    let warning = if failed.is_empty() {
        end.err()
            .map(|error| format!("Could not read all repository indexes ({error})."))
    } else {
        let mut uris: Vec<&str> = failed.iter().map(String::as_str).collect();
        uris.sort_unstable();
        let uris = uris.join(", ");
        Some(format!("Could not read repository indexes for {uris}."))
    };
    offers.restore_stale(last, &failed);
    (offers, warning)
}

fn offered_package(name: String, entry: &Object<'_>, uri: &str) -> Package {
    let version = entry.text_at(c"pkgver").unwrap_or_default();
    Package {
        version_available: Some(version_in(&version, &name).to_owned()),
        short_desc: entry.text_at(c"short_desc").unwrap_or_default(),
        tags: text_or_list(entry),
        maintainer: entry.text_at(c"maintainer").unwrap_or_default(),
        install_size: entry.number(c"installed_size").unwrap_or_default(),
        download_size: entry.number(c"filename-size").unwrap_or_default(),
        repository: Some(uri.to_owned()),
        arch: entry.text_at(c"architecture"),
        name,
        ..Package::default()
    }
}

fn add_installed(handle: &Handle, packages: &mut HashMap<String, Package>) -> io::Result<()> {
    let installed = match handle.installed() {
        // A new root has no database yet.
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        installed => installed?,
    };
    for entry in installed {
        let Some(name) = entry.text_at(c"pkgname") else {
            continue;
        };
        let package = packages.entry(name.clone()).or_insert_with(|| Package {
            name,
            short_desc: entry.text_at(c"short_desc").unwrap_or_default(),
            tags: text_or_list(&entry),
            ..Package::default()
        });
        set_installed(package, &entry);
    }
    Ok(())
}

fn set_installed(package: &mut Package, entry: &Object<'_>) {
    let version = entry.text_at(c"pkgver").unwrap_or_default();
    package.version_installed = Some(version_in(&version, &package.name).to_owned());
    if let Some(repository) = entry.text_at(c"repository") {
        package.repository = Some(repository);
    }
    if let Some(arch) = entry.text_at(c"architecture") {
        package.arch = Some(arch);
    }
    package.is_repolocked = entry.flag(c"repolock").unwrap_or_default();
    package.essential = entry.flag(c"essential").unwrap_or_default();
    // An interrupted transaction leaves one of these.
    let broken = ["unpacked", "half-removed", "broken"];
    let state = entry.text_at(c"state").unwrap_or_default();
    package.state = if broken.contains(&state.as_str()) {
        PkgState::Broken
    } else if entry.flag(c"hold").unwrap_or_default() {
        PkgState::OnHold
    } else {
        copies::state_by_version(package)
    };
}

fn text_or_list(entry: &Object<'_>) -> String {
    entry
        .text_at(c"tags")
        .unwrap_or_else(|| entry.texts_at(c"tags").join(", "))
}

/// The version in `name-version`.
pub fn version_in<'a>(package: &'a str, name: &str) -> &'a str {
    package
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('-'))
        .unwrap_or(package)
}
