// SPDX-License-Identifier: GPL-3.0-or-later
//! Resolves a transaction without carrying it out.

use super::inventory::version_in;
use crate::backend::transaction_preview::{
    installed_delta, PreviewOp, TransAction, TransactionError, TransactionPreview,
    TransactionPreviewItem,
};
use caerus_xbps::{Handle, Location, Object};
use std::collections::HashSet;
use std::ffi::CStr;
use std::io;

/// Resolves `operations` for the system, or for the root at `location`.
pub fn preview(
    location: Option<Location<'_>>,
    operations: &[PreviewOp],
) -> Result<TransactionPreview, TransactionError> {
    // A handle of its own: libxbps cannot take back a transaction.
    let mut handle = Handle::open(location)
        .map_err(|error| TransactionError::Other(format!("xbps_init failed: {error}")))?;
    enqueue(&mut handle, operations)?;
    if let Err(error) = handle.prepare() {
        return Err(refusal(&handle, &error));
    }
    let Some(plan) = handle.transaction() else {
        return Ok(TransactionPreview::default());
    };
    let mut preview = totals(&plan);
    let requests = Requests::new(operations);
    for entry in plan.items_at(c"packages") {
        let (item, change) = planned_item(&handle, &entry, &requests)?;
        preview.disk_size_change += change;
        preview.items.push(item);
    }
    Ok(preview)
}

fn enqueue(handle: &mut Handle, operations: &[PreviewOp]) -> Result<(), TransactionError> {
    let mut errors = Vec::new();
    for operation in operations {
        let result = match operation {
            PreviewOp::UpdateAll => handle.update_all(),
            PreviewOp::Install(name) | PreviewOp::Update(name) => handle.install(name, false),
            PreviewOp::Reinstall(name) => handle.install(name, true),
            PreviewOp::Remove(name) => handle.remove(name, false),
            PreviewOp::Purge(name) => handle.remove(name, true),
        };
        let refused = result.err().filter(|error| !is_harmless(operation, error));
        if let Some(error) = refused {
            let name = package_of(operation).unwrap_or("full system upgrade");
            errors.push(format!("{name}: {error}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(TransactionError::Other(errors.join("; ")))
    }
}

/// Nothing to do is no error, and neither is an upgrade that XBPS limits to
/// itself first.
fn is_harmless(operation: &PreviewOp, error: &io::Error) -> bool {
    match error.raw_os_error() {
        Some(libc::EEXIST) => true,
        Some(libc::EBUSY) => matches!(operation, PreviewOp::UpdateAll),
        _ => false,
    }
}

fn package_of(operation: &PreviewOp) -> Option<&str> {
    match operation {
        PreviewOp::UpdateAll => None,
        PreviewOp::Install(name)
        | PreviewOp::Update(name)
        | PreviewOp::Reinstall(name)
        | PreviewOp::Remove(name)
        | PreviewOp::Purge(name) => Some(name),
    }
}

fn refusal(handle: &Handle, error: &io::Error) -> TransactionError {
    let plan = handle.transaction();
    let texts = |key: &CStr| {
        plan.as_ref()
            .map_or_else(Vec::new, |plan| plan.texts_at(key))
    };
    let number = |key: &CStr| {
        plan.as_ref()
            .and_then(|plan| plan.number(key))
            .unwrap_or_default()
    };
    match error.raw_os_error() {
        Some(libc::ENODEV) => TransactionError::MissingDeps(texts(c"missing_deps")),
        Some(libc::ENOEXEC) => TransactionError::MissingShlibs(texts(c"missing_shlibs")),
        Some(libc::EAGAIN) => TransactionError::Conflicts(texts(c"conflicts")),
        Some(libc::ENOSPC) => TransactionError::NotEnoughSpace {
            need: number(c"total-installed-size"),
            free: number(c"disk-free-size"),
        },
        _ => TransactionError::Other(error.to_string()),
    }
}

fn totals(plan: &Object<'_>) -> TransactionPreview {
    let size = |key: &CStr| plan.number(key).unwrap_or_default();
    let count = |key: &CStr| u32::try_from(size(key)).unwrap_or(u32::MAX);
    TransactionPreview {
        total_download_size: size(c"total-download-size"),
        total_installed_size: size(c"total-installed-size"),
        total_removed_size: size(c"total-removed-size"),
        download_pkgs: count(c"total-download-pkgs"),
        install_pkgs: count(c"total-install-pkgs"),
        update_pkgs: count(c"total-update-pkgs"),
        remove_pkgs: count(c"total-remove-pkgs"),
        hold_pkgs: count(c"total-hold-pkgs"),
        ..TransactionPreview::default()
    }
}

struct Requests<'a> {
    update_all: bool,
    names: HashSet<&'a str>,
}

impl<'a> Requests<'a> {
    fn new(operations: &'a [PreviewOp]) -> Self {
        Self {
            update_all: operations
                .iter()
                .any(|operation| matches!(operation, PreviewOp::UpdateAll)),
            names: operations.iter().filter_map(package_of).collect(),
        }
    }

    fn include(&self, name: &str, action: TransAction) -> bool {
        (self.update_all && action != TransAction::Install) || self.names.contains(name)
    }
}

/// One package of the plan, and how much it changes the used disk space.
fn planned_item(
    handle: &Handle,
    entry: &Object<'_>,
    requests: &Requests<'_>,
) -> Result<(TransactionPreviewItem, i128), TransactionError> {
    let name = entry.text_at(c"pkgname").unwrap_or_default();
    let package = entry.text_at(c"pkgver").unwrap_or_default();
    let code = entry.number(c"transaction").unwrap_or_default();
    let action = u8::try_from(code).map_or(TransAction::Unknown, TransAction::from_raw);
    // The user would confirm a plan without seeing this entry.
    if name.is_empty() || package.is_empty() || action == TransAction::Unknown {
        return Err(TransactionError::Other(format!(
            "the transaction contains an entry Caerus cannot display \
             (package \"{name}\", action {code}); nothing was changed"
        )));
    }
    let installed_size = entry.number(c"installed_size").unwrap_or_default();
    let installed = handle.installed_package(&name);
    let previous = installed.as_ref();
    let previous_version = previous.and_then(|package| package.text_at(c"pkgver"));
    let previous_size = previous.and_then(|package| package.number(c"installed_size"));
    let item = TransactionPreviewItem {
        pkgver: version_in(&package, &name).to_owned(),
        previous_version: previous_version.map(|version| version_in(&version, &name).to_owned()),
        requested: requests.include(&name, action),
        pkgname: name,
        action,
        installed_size,
        download_size: entry.number(c"filename-size").unwrap_or_default(),
    };
    Ok((item, installed_delta(action, previous_size, installed_size)))
}
