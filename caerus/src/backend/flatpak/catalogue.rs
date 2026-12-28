// SPDX-License-Identifier: GPL-3.0-or-later
//! The installed and the available apps with their descriptions.
use super::command::query;
use super::parse::{parse_flatpak_list, parse_remote_ls};
use super::FlatpakApp;
use crate::backend::flatpak_session::FlatpakScope;
use std::collections::BTreeMap;
use std::time::Duration;

/// An installed app hides every remote's offer of the same (id, branch):
/// Flatpak can't install a ref twice in one installation. Offers of an app
/// that isn't installed are deduplicated by (id, branch, remote) instead,
/// so the same ID on two remotes (flathub and flathub-beta) or two
/// branches stays two rows, and every action can name exactly which one it
/// means.
pub(super) fn merge_apps(
    installed: Vec<FlatpakApp>,
    available: Vec<FlatpakApp>,
) -> Vec<FlatpakApp> {
    let installed_refs: std::collections::BTreeSet<_> = installed
        .iter()
        .map(|app| (app.id.clone(), app.branch.clone(), app.arch.clone()))
        .collect();
    let mut apps = BTreeMap::new();
    for app in installed
        .into_iter()
        .chain(available.into_iter().filter(|app| {
            !installed_refs.contains(&(app.id.clone(), app.branch.clone(), app.arch.clone()))
        }))
    {
        apps.entry((
            app.id.clone(),
            app.branch.clone(),
            app.arch.clone(),
            app.remote.clone(),
        ))
        .or_insert(app);
    }
    apps.into_values().collect()
}

/// One load's result. `warnings` lists the parts that failed without
/// failing the whole load (an unreachable remote, say), so installed apps
/// stay visible and manageable.
#[derive(Debug, Default)]
pub struct Catalogue {
    pub apps: Vec<FlatpakApp>,
    pub warnings: Vec<String>,
    /// Every configured remote, including ones with no apps listed yet, so a
    /// cold (never refreshed) remote can still have its metadata fetched.
    pub remotes: Vec<String>,
    /// Remotes that could not be listed because the installation holds no
    /// cached summary for them. Flatpak deletes it when the installation's
    /// last app is uninstalled; refreshing the remote downloads it again.
    pub uncached: Vec<String>,
}

/// Flatpak's error when `remote-ls --cached` finds no summary on disk.
const NO_CACHED_SUMMARY: &str = "No cached summary for remote";

/// A load's catalogue, plus the remotes whose AppStream data is missing or
/// stale and worth refreshing afterwards.
pub(super) fn load_apps(scope: FlatpakScope) -> (Result<Catalogue, String>, Vec<String>) {
    match load_apps_with(scope, query) {
        Ok(mut catalogue) => {
            let mut stale = attach_appstream(&mut catalogue.apps, &catalogue.remotes, scope, query);
            for remote in &catalogue.uncached {
                if !stale.contains(remote) {
                    stale.push(remote.clone());
                }
            }
            (Ok(catalogue), stale)
        }
        Err(e) => (Err(e), Vec::new()),
    }
}

/// Downloads `remotes`' AppStream data; true if any of it changed.
pub(super) fn refresh_appstream(scope: FlatpakScope, remotes: &[String]) -> bool {
    let mut refreshed = false;
    for remote in remotes {
        match query(&["update", scope.flag(), "--appstream", "--", remote]) {
            Ok(_) => refreshed = true,
            Err(e) => eprintln!("caerus: could not refresh AppStream data for {remote}: {e}"),
        }
    }
    refreshed
}

/// AppStream data older than this is refreshed (after the catalogue is
/// shown, never before).
/// A remote whose AppStream refresh was attempted is not tried again sooner.
pub(super) const REFRESH_RETRY_AFTER: Duration = Duration::from_secs(5 * 60);

const APPSTREAM_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// The directory of `scope`'s Flatpak installation.
fn installation_dir(scope: FlatpakScope) -> Option<std::path::PathBuf> {
    let (var, fallback) = match scope {
        FlatpakScope::User => ("FLATPAK_USER_DIR", None),
        FlatpakScope::System => ("FLATPAK_SYSTEM_DIR", Some("/var/lib/flatpak")),
    };
    std::env::var_os(var)
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| match fallback {
            Some(path) => Some(path.into()),
            None => crate::backend::user_dirs::xdg_home("XDG_DATA_HOME", ".local/share")
                .map(|data| data.join("flatpak")),
        })
}

/// Gives each app its remote's AppStream details (summary, icon,
/// categories…) from the data already on disk; never touches the network.
/// Returns the remotes whose data is missing or a week old, for the worker
/// to refresh once the catalogue is shown. Best effort: a remote without
/// usable data just leaves its apps without details, and is logged rather
/// than reported as a catalogue warning, since every app is still listed
/// and manageable.
fn attach_appstream(
    apps: &mut [FlatpakApp],
    configured: &[String],
    scope: FlatpakScope,
    query: impl Fn(&[&str]) -> Result<String, String>,
) -> Vec<String> {
    use crate::backend::flatpak_appstream as appstream;
    let Some(installation) = installation_dir(scope) else {
        return Vec::new();
    };
    let arch = match query(&["--default-arch"]) {
        Ok(arch) if !arch.trim().is_empty() => arch.trim().to_string(),
        _ => return Vec::new(),
    };
    let mut stale = Vec::new();
    let remotes: std::collections::BTreeSet<String> = apps
        .iter()
        .map(|app| app.remote.clone())
        .chain(configured.iter().cloned())
        .collect();
    let mut details = std::collections::HashMap::new();
    for remote in remotes.iter().filter(|r| !r.is_empty()) {
        let dir = appstream::appstream_dir(&installation, remote, &arch);
        if appstream::is_stale(&dir, APPSTREAM_MAX_AGE) {
            stale.push(remote.clone());
        }
        match appstream::load(&dir) {
            Ok(catalogue) => {
                details.insert(remote.clone(), catalogue);
            }
            Err(e) => eprintln!("caerus: {e}"),
        }
    }
    for app in apps {
        app.meta = details
            .get(&app.remote)
            .and_then(|catalogue| catalogue.get(&app.id))
            .cloned();
    }
    stale
}

/// Only listing the installed apps is fatal; listing remotes, or any one
/// remote's catalogue, failing becomes a warning instead.
pub(super) fn load_apps_with(
    scope: FlatpakScope,
    query: impl Fn(&[&str]) -> Result<String, String>,
) -> Result<Catalogue, String> {
    let scope_flag = scope.flag();
    let installed = parse_flatpak_list(&query(&[
        "list",
        scope_flag,
        "--app",
        "--columns=application:full,name:full,version:full,branch:full,arch:full,origin:full,size",
    ])?);
    let mut warnings = Vec::new();
    let remotes = query(&["remotes", scope_flag, "--columns=name:full"]).unwrap_or_else(|e| {
        warnings.push(e);
        String::new()
    });
    let mut available = Vec::new();
    let mut uncached = Vec::new();
    let remote_names: Vec<String> = remotes
        .lines()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    for remote in remote_names.iter().map(String::as_str) {
        match query(&[
            "remote-ls",
            scope_flag,
            "--app",
            "--cached",
            "--columns=application:full,name:full,version:full,branch:full,arch:full,installed-size",
            "--",
            remote,
        ]) {
            Ok(output) => available.extend(parse_remote_ls(remote, &output)),
            Err(e) => {
                if e.contains(NO_CACHED_SUMMARY) {
                    uncached.push(remote.to_owned());
                }
                warnings.push(e);
            }
        }
    }
    for warning in &warnings {
        eprintln!("caerus: {warning}");
    }
    Ok(Catalogue {
        apps: merge_apps(installed, available),
        warnings,
        remotes: remote_names,
        uncached,
    })
}
