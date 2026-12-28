// SPDX-License-Identifier: GPL-3.0-or-later
//! The packages of the repositories and of this system.
use super::worker::run;
use crate::backend::package::{Package, PkgMark, PkgState, RepoCopy};
use std::collections::{HashMap, HashSet};

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(super) struct ApkRecord {
    pub(super) name: String,
    pub(super) version: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default)]
    arch: String,
    #[serde(default)]
    pub(super) license: String,
    #[serde(default)]
    maintainer: String,
    #[serde(default)]
    pub(super) url: String,
    #[serde(default)]
    pub(super) file_size: u64,
    #[serde(default)]
    pub(super) installed_size: u64,
    #[serde(default)]
    pub(super) repositories: Vec<String>,
}

pub(super) fn load() -> Result<Vec<Package>, String> {
    load_with(run)
}

pub(super) fn load_with(
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
) -> Result<Vec<Package>, String> {
    const FIELDS: &str = "name,version,description,arch,license,maintainer,url,file-size,installed-size,repositories";
    let all = query(&[
        "query",
        "--from",
        "repositories",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let ins = query(&[
        "query",
        "--installed",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let up = query(&[
        "query",
        "--upgradable",
        "--fields",
        FIELDS,
        "--format",
        "json",
        "*",
    ])?;
    let installed = records(&ins)?
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect::<HashMap<_, _>>();
    let ups = records(&up)?
        .into_iter()
        .map(|p| p.name)
        .collect::<HashSet<_>>();
    let mut map = HashMap::new();
    for available in records(&all)? {
        let old = installed.get(&available.name);
        map.insert(
            available.name.clone(),
            Package {
                name: available.name,
                version_installed: old.map(|p| p.version.clone()),
                version_available: Some(available.version),
                short_desc: available.description,
                long_desc: None,
                tags: available.license,
                maintainer: available.maintainer,
                install_size: available.installed_size,
                download_size: available.file_size,
                repository: repository_url(&available.repositories),
                state: if old.is_some() {
                    if ups.contains(old.map(|p| p.name.as_str()).unwrap_or_default()) {
                        PkgState::Upgradable
                    } else {
                        PkgState::Installed
                    }
                } else {
                    PkgState::NotInstalled
                },
                mark: PkgMark::None,
                essential: false,
                arch: Some(available.arch),
                is_orphan: false,
                is_repolocked: false,
                candidate_stale: false,
            },
        );
    }
    for (n, p) in installed {
        map.entry(n.clone()).or_insert(Package {
            name: n,
            version_installed: Some(p.version),
            version_available: None,
            short_desc: p.description,
            tags: p.license,
            maintainer: p.maintainer,
            download_size: p.file_size,
            repository: repository_url(&p.repositories),
            install_size: p.installed_size,
            state: PkgState::Installed,
            arch: Some(p.arch),
            ..Package::default()
        });
    }
    let mut v = map.into_values().collect::<Vec<_>>();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

pub(super) fn records(s: &str) -> Result<Vec<ApkRecord>, String> {
    serde_json::from_str(s).map_err(|error| format!("could not parse APK query JSON: {error}"))
}

pub(super) fn repository_url(repositories: &[String]) -> Option<String> {
    repositories
        .iter()
        .find(|repo| repo.as_str() != "lib/apk/db/installed")
        .cloned()
}

/// Repository copies of one `apk query` record. apk reports, per
/// name+version record, every repository index that carries exactly that
/// version; `extra` passes `--all-matches` so every version yields a record
/// (without it apk returns only the best match). Assumes apk-tools v3 query
/// semantics (not verifiable on the dev machine, which has no apk). apk does not
/// record which repository an installed package came from (only the
/// `lib/apk/db/installed` marker), so `installed_from` stays unset.
pub(super) fn repo_copies(version: &str, repositories: &[String]) -> Vec<RepoCopy> {
    repositories
        .iter()
        .filter(|repo| repo.as_str() != "lib/apk/db/installed")
        .map(|repo| RepoCopy {
            repository: repo.clone(),
            version: version.to_string(),
        })
        .collect()
}

/// Copies across every record `apk query --all-matches` returned for `name`
/// (one record per distinct version), in the order apk reported them.
pub(super) fn repo_copies_all(name: &str, rows: &[ApkRecord]) -> Vec<RepoCopy> {
    rows.iter()
        .filter(|r| r.name == name)
        .flat_map(|r| repo_copies(&r.version, &r.repositories))
        .collect()
}
