// SPDX-License-Identifier: GPL-3.0-or-later
//! What a transaction would do, from a simulated run.
use super::details::safe;
use super::inventory::{records, ApkRecord};
use super::worker::run;
use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use std::collections::HashMap;
use std::process::Command;

pub(super) fn preview(ops: &[PreviewOp]) -> Result<TransactionPreview, TransactionError> {
    use crate::backend::transaction_preview::{TransAction, TransactionPreviewItem};
    if ops.is_empty() {
        return Ok(TransactionPreview::default());
    }
    let mut kind = None;
    let mut names = Vec::new();
    let mut full_upgrade = false;
    for op in ops {
        let (verb, name) = match op {
            PreviewOp::Install(name) => ("add", name),
            PreviewOp::Update(name) => ("upgrade", name),
            PreviewOp::Remove(name) => ("del", name),
            PreviewOp::Reinstall(name) => {
                return Err(TransactionError::Other(format!(
                    "Reinstallation is unavailable with the APK backend ({name})"
                )));
            }
            PreviewOp::Purge(name) => {
                return Err(TransactionError::Other(format!(
                    "APK does not provide Void-style recursive purge ({name})"
                )));
            }
            #[cfg(feature = "apk")]
            PreviewOp::FullUpgrade => {
                if ops.len() != 1 {
                    return Err(TransactionError::Other(
                        "A full APK upgrade cannot be combined with other preview operations"
                            .into(),
                    ));
                }
                full_upgrade = true;
                kind = Some("upgrade");
                continue;
            }
        };
        if !safe(name) {
            return Err(TransactionError::Other("Invalid package name".into()));
        }
        if kind.is_some_and(|previous| previous != verb) {
            return Err(TransactionError::Other(
                "APK preview cannot safely combine installation, upgrade, and removal requests; apply one operation type at a time".into(),
            ));
        }
        kind = Some(verb);
        names.push(name.as_str());
    }
    if names.is_empty() && !full_upgrade {
        return Ok(TransactionPreview::default());
    }
    names.sort_unstable();
    names.dedup();
    let verb = kind.ok_or_else(|| TransactionError::Other("empty APK preview".into()))?;
    let mut command = Command::new("apk");
    command
        .env("LC_ALL", "C")
        .args([verb, "--simulate", "--no-progress"]);
    if verb == "upgrade" {
        // The helper never self-upgrades apk mid-transaction; preview the same plan.
        command.arg("--no-self-upgrade");
    }
    if !full_upgrade {
        command.arg("--");
    }
    command.args(&names);
    let output = command
        .output()
        .map_err(|error| TransactionError::Other(format!("could not run apk: {error}")))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    if !output.status.success() {
        return Err(TransactionError::Other(text.trim().to_owned()));
    }
    let blocked = blocked_removals(&text);
    if verb == "del" && !blocked.is_empty() {
        return Err(TransactionError::Other(format!(
            "APK would keep these packages because installed packages or world entries still need them:\n{}",
            blocked.join("\n")
        )));
    }
    let plan = parse_simulation(&text).ok_or_else(|| {
        TransactionError::Other(format!(
            "APK simulation returned an unrecognized transaction plan; refusing an incomplete preview. Output: {}",
            text.trim()
        ))
    })?;
    let mut p = TransactionPreview::default();
    let (available, installed) = plan_records(
        run,
        &plan
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|error| {
        TransactionError::Other(format!("could not look up APK package sizes: {error}"))
    })?;
    // Index once: a plan can hold hundreds of packages, each of which would
    // otherwise rescan every record. `names` is sorted and deduplicated.
    let by_version: HashMap<(&str, &str), &_> = available
        .iter()
        .map(|row| ((row.name.as_str(), row.version.as_str()), row))
        .collect();
    for (name, version, action) in plan {
        let record = by_version.get(&(name.as_str(), version.as_str())).copied();
        let previous_record = installed.get(&name);
        let previous_version = previous_record.map(|row| row.version.clone());
        let installed_size = if action == TransAction::Remove {
            previous_record.map_or(0, |row| row.installed_size)
        } else {
            record.map_or(0, |row| row.installed_size)
        };
        let item = TransactionPreviewItem {
            requested: (full_upgrade && action != TransAction::Install)
                || names.binary_search(&name.as_str()).is_ok(),
            previous_version,
            pkgname: name,
            pkgver: version,
            action,
            installed_size,
            download_size: if action == TransAction::Remove {
                0
            } else {
                record.map_or(0, |row| row.file_size)
            },
        };
        match action {
            TransAction::Install => {
                p.install_pkgs += 1;
                p.download_pkgs += 1;
                p.total_download_size = p.total_download_size.saturating_add(item.download_size);
                p.total_installed_size = p.total_installed_size.saturating_add(item.installed_size);
            }
            TransAction::Update | TransAction::Reinstall => {
                p.update_pkgs += 1;
                p.download_pkgs += 1;
                p.total_download_size = p.total_download_size.saturating_add(item.download_size);
                if let (Some(new), Some(old)) = (record, previous_record) {
                    p.total_installed_size = p
                        .total_installed_size
                        .saturating_add(new.installed_size.saturating_sub(old.installed_size));
                    p.total_removed_size = p
                        .total_removed_size
                        .saturating_add(old.installed_size.saturating_sub(new.installed_size));
                }
            }
            TransAction::Remove => {
                p.remove_pkgs += 1;
                p.total_removed_size = p.total_removed_size.saturating_add(item.installed_size);
            }
            _ => {}
        }
        if action == TransAction::Remove || record.is_some() {
            p.disk_size_change += crate::backend::transaction_preview::installed_delta(
                action,
                previous_record.map(|row| row.installed_size),
                item.installed_size,
            );
        }
        p.items.push(item);
    }
    Ok(p)
}

/// Sizes for every package in a preview plan: available versions and the
/// installed ones, each in a single `apk query` (names apk does not know are
/// skipped, not errors), so previewing a full upgrade costs two calls in total.
/// A failed query or unreadable output is an error, not a plan without sizes.
pub(super) fn plan_records(
    mut query: impl FnMut(&[&str]) -> Result<String, String>,
    names: &[&str],
) -> Result<(Vec<ApkRecord>, HashMap<String, ApkRecord>), String> {
    if names.is_empty() {
        return Ok((Vec::new(), HashMap::new()));
    }
    let mut fetch = |installed: bool, fields: &str| {
        let mut args = vec!["query"];
        if installed {
            args.push("--installed");
        } else {
            args.extend(["--from", "repositories", "--all-matches"]);
        }
        args.extend(["--fields", fields, "--format", "json"]);
        args.extend(names);
        records(&query(&args)?)
    };
    let available = fetch(false, "name,version,file-size,installed-size")?;
    let installed = fetch(true, "name,version,installed-size")?
        .into_iter()
        .map(|row| (row.name.clone(), row))
        .collect();
    Ok((available, installed))
}

pub(super) fn parse_simulation(
    output: &str,
) -> Option<
    Vec<(
        String,
        String,
        crate::backend::transaction_preview::TransAction,
    )>,
> {
    use crate::backend::transaction_preview::TransAction;
    let mut items = Vec::new();
    let mut expected_total = None;
    for line in output.lines().map(str::trim) {
        if !line.starts_with('(') {
            continue;
        }
        let (counter, rest) = line.split_once(')')?;
        // apk pads the ordinal to the total's width: "( 1/79)".
        let (ordinal, total) = counter.trim_start_matches('(').split_once('/')?;
        let (ordinal, total): (usize, usize) =
            (ordinal.trim().parse().ok()?, total.trim().parse().ok()?);
        // The plan must be numbered 1..=total without gaps or repeats.
        if ordinal != items.len() + 1 || ordinal > total {
            return None;
        }
        // Every row repeats the same announced total.
        if expected_total.is_some_and(|first| first != total) {
            return None;
        }
        expected_total = Some(total);
        let (verb, package) = rest.trim().split_once(' ')?;
        let (name, version) = package.split_once(' ')?;
        // A package pinned to a tagged repository prints as "name@tag".
        let name = match name.split_once('@') {
            Some((name, tag)) if safe(tag) => name,
            Some(_) => return None,
            None => name,
        };
        let action = match verb {
            "Installing" => TransAction::Install,
            "Upgrading" | "Downgrading" => TransAction::Update,
            // "Replacing" swaps in another build of the same version.
            "Reinstalling" | "Replacing" => TransAction::Reinstall,
            "Purging" | "Removing" => TransAction::Remove,
            _ => return None,
        };
        if !safe(name) || !version.starts_with('(') || !version.ends_with(')') {
            return None;
        }
        let version = &version[1..version.len() - 1];
        let version = version.rsplit_once(" -> ").map_or(version, |(_, new)| new);
        items.push((name.to_owned(), version.to_owned(), action));
    }
    if items.is_empty() {
        // A genuine no-op prints only the summary line.
        let no_op = output
            .lines()
            .map(str::trim)
            .any(|l| l.starts_with("OK:") || l == "No changes");
        return no_op.then_some(items);
    }
    // A truncated plan (fewer rows than announced) must not be confirmable.
    (expected_total == Some(items.len())).then_some(items)
}

/// `apk del` exits successfully but only drops the world constraint when other
/// packages or world entries still need a requested one; it lists them as
/// `name: dependents`, wrapping dependents onto further, deeper-indented lines
/// (which may themselves contain a colon, as in `cmd:git`).
pub(super) fn blocked_removals(output: &str) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    let mut row_indent = None;
    for line in output.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if line.contains("are not removed due to:") {
            row_indent = Some(usize::MAX);
        } else if let Some(first) = row_indent.filter(|_| indent > 0 && !trimmed.is_empty()) {
            match rows.last_mut() {
                Some(row) if indent > first => {
                    row.push(' ');
                    row.push_str(trimmed.trim_end());
                }
                _ => {
                    row_indent = Some(indent);
                    rows.push(trimmed.trim_end().to_owned());
                }
            }
        } else {
            row_indent = None;
        }
    }
    rows
}
