// SPDX-License-Identifier: GPL-3.0-or-later
//! The changes that the user has reviewed: `name-version:action`, separated by
//! commas.
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;

const ACTIONS: [&str; 7] = [
    "install",
    "update",
    "reinstall",
    "remove",
    "configure",
    "hold",
    "download",
];

/// Whether `xbps-install -n` or `xbps-remove -n` lists the same changes.
pub fn is_dry_run(plan: &str, output: &str) -> bool {
    let plan = plan.split(',').filter(|entry| !entry.is_empty());
    parse_dry_run(output) == Some(plan.map(String::from).collect())
}

/// `None` if there is any line whose meaning is unknown.
pub fn parse_dry_run(output: &str) -> Option<BTreeSet<String>> {
    let lines = output.lines().filter(|line| !line.trim().is_empty());
    lines
        .map(|line| {
            let mut fields = line.split_whitespace();
            let (package, action) = (fields.next()?, fields.next()?);
            let is_known = ACTIONS.contains(&action);
            is_known.then(|| format!("{package}:{action}"))
        })
        .collect()
}
