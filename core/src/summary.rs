// SPDX-License-Identifier: GPL-3.0-or-later
//! What a package manager is about to do, as it says before it asks.
use crate::backend::Backend;
use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;

const XBPS_HEADINGS: [(&str, &str); 6] = [
    ("will be installed:", "install"),
    ("will be updated:", "update"),
    ("will be configured:", "configure"),
    ("will be removed:", "remove"),
    ("will be downloaded:", DOWNLOAD),
    ("are on hold:", "hold"),
];
/// Lists packages a second time.
const DOWNLOAD: &str = "download";
const APK_HEADINGS: [(&str, &str); 5] = [
    ("The following packages will be REMOVED:", "remove"),
    ("The following packages will be DOWNGRADED:", "update"),
    ("The following packages will be upgraded:", "update"),
    ("The following NEW packages will be installed:", "install"),
    ("The following packages will be reinstalled:", "reinstall"),
];
const APK_UNAVAILABLE: &str = "The following packages are no longer available from a repository:";

/// The entries of a reviewed plan that have not been found yet.
struct Plan<'a>(BTreeSet<&'a str>);

impl Plan<'_> {
    fn take(&mut self, package: &str, action: &str) -> Option<()> {
        self.0.remove(&*format!("{package}:{action}")).then_some(())
    }
}

/// Whether the summary has exactly the changes of the plan. Where they end is
/// up to each package manager, and what is not understood is a difference.
pub fn is_planned(backend: Backend, plan: &str, summary: &str) -> bool {
    let mut plan = Plan(plan.split(',').collect());
    if plan.0.contains("") {
        return false;
    }
    let lines = summary
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty());
    let found = match backend {
        Backend::Xbps => take_xbps(&mut plan, lines),
        Backend::Apk => take_apk(&mut plan, lines),
    };
    found.is_some() && plan.0.is_empty()
}

/// Whether removing the `requested` packages leaves every other entry of
/// `/etc/apk/world` alone. APK also deletes the entries of packages that
/// something else still needs, and does not say so.
pub fn is_world_kept(world: &str, requested: &[&str], summary: &str) -> bool {
    if summary.contains("not removed due to") {
        return false;
    }
    let lines = summary.lines().map(str::trim);
    let removed: BTreeSet<_> = lines
        .skip_while(|line| apk_heading(line) != Some("remove"))
        .skip(1)
        .filter(|line| !line.is_empty())
        .map_while(|line| line.split_once(" (").map(|(name, _)| name))
        .collect();
    world.split_ascii_whitespace().all(|entry| {
        let entry = entry.strip_prefix('!').unwrap_or(entry);
        let end = entry.find(['@', '<', '>', '=', '~']);
        let name = &entry[..end.unwrap_or(entry.len())];
        !requested.contains(&name) || removed.contains(name)
    })
}

/// A heading has the number of lines that follow it.
fn take_xbps<'a>(plan: &mut Plan, lines: impl Iterator<Item = &'a str>) -> Option<()> {
    let mut action = "";
    let mut left = 0;
    for line in lines {
        match xbps_heading(line) {
            Some(_) if left != 0 => return None,
            Some(heading) => (left, action) = heading,
            None if left != 0 => {
                left -= 1;
                if action != DOWNLOAD {
                    take_xbps_package(plan, line, action)?;
                }
            }
            // Messages of the packages themselves come after the summary.
            None if line.starts_with("[*]") && line.ends_with(" message:") => break,
            None if is_unknown_heading(line) => return None,
            None => {}
        }
    }
    (left == 0).then_some(())
}

/// The summary does not tell reinstalling from installing.
fn take_xbps_package(plan: &mut Plan, line: &str, action: &str) -> Option<()> {
    let package = match line.contains(" (") {
        true => new_package(line)?,
        false => line.into(),
    };
    let found = plan.take(&package, action);
    found.or_else(|| match action {
        "install" => plan.take(&package, "reinstall"),
        _ => None,
    })
}

fn take_apk<'a>(plan: &mut Plan, lines: impl Iterator<Item = &'a str>) -> Option<()> {
    let mut action = None;
    for line in lines {
        let is_end = line == APK_UNAVAILABLE
            || line.starts_with("After this operation,")
            || line.starts_with("Need to download ");
        if is_end {
            action = None;
        } else if let Some(next) = apk_heading(line) {
            action = Some(next);
        } else if line.starts_with("The following") {
            return None;
        } else if let Some(action) = action {
            plan.take(&new_package(line)?, action)?;
        }
    }
    Some(())
}

/// `2 packages will be installed:`
fn xbps_heading(line: &str) -> Option<(usize, &str)> {
    let (count, rest) = line.split_once(' ')?;
    let (_, text) = rest.split_once(' ')?;
    let (_, action) = XBPS_HEADINGS.iter().find(|(known, _)| *known == text)?;
    Some((count.parse().ok()?, action))
}

fn is_unknown_heading(line: &str) -> bool {
    line.starts_with(|c: char| c.is_ascii_digit()) && line.contains(" package")
}

fn apk_heading(line: &str) -> Option<&'static str> {
    let heading = APK_HEADINGS.iter().find(|(text, _)| *text == line);
    heading.map(|(_, action)| *action)
}

/// `name (version)` or `name (old -> new)`
fn new_package(line: &str) -> Option<String> {
    let (name, versions) = line.split_once(" (")?;
    let versions = versions.strip_suffix(')')?;
    let new = versions
        .rsplit_once(" -> ")
        .map_or(versions, |(_, new)| new);
    Some(format!("{name}-{new}"))
}
