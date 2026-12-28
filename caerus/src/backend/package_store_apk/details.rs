// SPDX-License-Identifier: GPL-3.0-or-later
//! What one package needs, what needs it, and its other details.
use super::inventory::{records, repo_copies_all};
use super::version::compare_versions;
use super::worker::run;
use super::world_names;
use crate::backend::package::PackageExtraInfo;
use std::collections::{HashMap, HashSet};

pub(super) fn safe(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('-')
        && n != "."
        && n != ".."
        && !n.ends_with(".apk")
        && n.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"+_.-".contains(&c))
}

pub(super) fn info(n: &str, flag: &str) -> Option<Vec<String>> {
    if !safe(n) {
        return None;
    }
    if flag == "--depends" {
        return dependencies(n, run);
    }
    let out = run(&["info", flag, n]).ok()?;
    Some(
        out.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.ends_with(':'))
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) fn dependencies(
    name: &str,
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
) -> Option<Vec<String>> {
    let installed = query(&[
        "query",
        "--installed",
        "--fields",
        "depends",
        "--format",
        "json",
        name,
    ])
    .ok()
    .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
    // A successful query with no matches is an empty array, not a command error.
    // A matched package with no depends field genuinely has no dependencies.
    let value =
        match installed.filter(|value| value.as_array().is_some_and(|rows| !rows.is_empty())) {
            Some(value) => value,
            None => serde_json::from_str(
                &query(&["query", "--fields", "depends", "--format", "json", name]).ok()?,
            )
            .ok()?,
        };
    Some(
        value
            .as_array()?
            .iter()
            .filter_map(|record| record.get("depends")?.as_array())
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) fn installed_reverse_dependencies() -> Option<HashMap<String, Vec<String>>> {
    let json = run(&[
        "query",
        "--installed",
        "--fields",
        "name,depends,provides",
        "--format",
        "json",
        "*",
    ])
    .ok()?;
    reverse_dependencies(&json)
}

/// Maps each installed package to the installed packages that need it, by name
/// (`apk info --rdepends` prints versioned names). A dependency counts only when
/// exactly one installed package satisfies it, by name or a `provides` entry:
/// removing one of several providers breaks nothing. File-path dependencies
/// (`/bin/sh`) and conflicts (`!foo`) have no package to point at and are skipped.
pub(super) fn reverse_dependencies(json: &str) -> Option<HashMap<String, Vec<String>>> {
    #[derive(serde::Deserialize)]
    struct Installed {
        name: String,
        #[serde(default)]
        depends: Vec<String>,
        #[serde(default)]
        provides: Vec<String>,
    }
    fn constraint_name(constraint: &str) -> &str {
        constraint
            .split(['<', '>', '=', '~'])
            .next()
            .unwrap_or(constraint)
    }
    let rows: Vec<Installed> = serde_json::from_str(json).ok()?;
    let mut providers: HashMap<&str, HashSet<&str>> = HashMap::new();
    for row in &rows {
        providers.entry(&row.name).or_default().insert(&row.name);
        for provided in &row.provides {
            providers
                .entry(constraint_name(provided))
                .or_default()
                .insert(&row.name);
        }
    }
    let mut graph: HashMap<String, Vec<String>> = HashMap::new();
    for row in &rows {
        for dep in &row.depends {
            if dep.starts_with(['!', '/']) {
                continue;
            }
            let Some(candidates) = providers.get(constraint_name(dep)) else {
                continue;
            };
            let mut candidates = candidates.iter();
            if let (Some(&provider), None) = (candidates.next(), candidates.next()) {
                if provider != row.name {
                    graph
                        .entry(provider.to_owned())
                        .or_default()
                        .push(row.name.clone());
                }
            }
        }
    }
    for dependents in graph.values_mut() {
        dependents.sort_unstable();
        dependents.dedup();
    }
    Some(graph)
}

/// Every installed package that directly or indirectly needs one of `roots`,
/// paired with the package that pulled it in. Roots are never reported.
pub(super) fn transitive_rdeps(
    graph: &HashMap<String, Vec<String>>,
    roots: &[String],
) -> Vec<(String, String)> {
    let mut visited: HashSet<&str> = roots.iter().map(String::as_str).collect();
    let mut frontier: Vec<&str> = roots.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    while let Some(current) = frontier.pop() {
        for dependent in graph.get(current).into_iter().flatten() {
            if visited.insert(dependent) {
                out.push((dependent.clone(), current.to_owned()));
                frontier.push(dependent);
            }
        }
    }
    out
}

pub(super) fn extra(n: &str) -> Option<PackageExtraInfo> {
    if !safe(n) {
        return None;
    }
    let mut x = PackageExtraInfo::default();
    let query = run(&[
        "query",
        "--all-matches",
        "--fields",
        "name,version,url,license,file-size,repositories",
        "--format",
        "json",
        n,
    ])
    .ok()?;
    let all = records(&query).ok()?;
    x.repo_copies = repo_copies_all(n, &all);
    // The detail fields describe the newest version when several match.
    let record = all.into_iter().filter(|r| r.name == n).reduce(|best, r| {
        if compare_versions(&r.version, &best.version) == std::cmp::Ordering::Greater {
            r
        } else {
            best
        }
    })?;
    x.homepage = Some(record.url);
    x.license = Some(record.license);
    x.repository = record
        .repositories
        .into_iter()
        .find(|repo| repo != "lib/apk/db/installed");
    x.download_size = record.file_size;
    let installed = run(&[
        "query",
        "--installed",
        "--fields",
        "name,version",
        "--format",
        "json",
        n,
    ])
    .ok()
    .and_then(|json| records(&json).ok())
    .is_some_and(|rows| rows.iter().any(|row| row.name == n));
    x.installed = installed;
    if installed {
        if let Ok(world) = std::fs::read_to_string("/etc/apk/world") {
            x.apk_world_root = Some(world_names(&world).contains(n));
        }
    }
    if let Some(provides) = info(n, "--provides") {
        x.provides = provides;
    }
    if let Some(replaces) = info(n, "--replaces") {
        x.replaces = replaces;
    }
    Some(x)
}
