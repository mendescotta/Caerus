// SPDX-License-Identifier: GPL-3.0-or-later
//! Joining the catalogue with the installed AppImages.
use super::status::chip;
use crate::backend::appimage::AppImageApp;
use crate::backend::appimage_hub::{installed_app, same_repo, HubApp};
use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
use crate::ui::appimage::{repo_key, AppStatus};
use crate::ui::discover_items::{category_of, AppKey, Entry, Icon, Offer, OfferKey};
use std::collections::HashSet;
use std::rc::Rc;

/// An installed AppImage, a catalogue entry, or both.
#[derive(Clone)]
pub(super) struct StoreApp {
    pub(super) installed: Option<AppImageApp>,
    pub(super) hub: Option<Rc<HubApp>>,
}

impl StoreApp {
    pub(super) fn key(&self) -> AppKey {
        match (&self.installed, &self.hub) {
            (Some(app), _) => AppKey::Installed(app.desktop_path.clone()),
            (None, hub) => AppKey::Catalogue(hub.as_deref().map(repo_key).unwrap_or_default()),
        }
    }

    pub(super) fn entry(&self, status: Option<&AppStatus>) -> Entry {
        let hub = self.hub.as_deref();
        let installed = self.installed.as_ref();
        let name = installed.map(|app| &app.name).or(hub.map(|app| &app.name));
        let summary = match (hub, installed) {
            (Some(hub), _) if !hub.description.is_empty() => hub.description.clone(),
            (_, Some(app)) => version(app).to_string(),
            _ => String::new(),
        };
        let icon = match (installed.and_then(|app| app.icon_path.clone()), hub) {
            (Some(file), _) => Icon::File(file),
            (
                None,
                Some(HubApp {
                    icon: Some(icon), ..
                }),
            ) => Icon::Hub(icon.clone()),
            _ => Icon::None,
        };
        Entry {
            name: name.cloned().unwrap_or_default(),
            developer: match (hub, installed) {
                (Some(hub), _) => developer(hub),
                (None, Some(app)) => update_source_label(&app.update_source),
                (None, None) => String::new(),
            },
            summary,
            category: category_of(hub.map_or(&[], |app| &app.categories)),
            icon,
            offers: vec![Offer {
                key: OfferKey::AppImage(self.key()),
                installed: installed.is_some(),
                chip: status.map(chip),
            }],
        }
    }
}

/// The names of the catalogue entries sharing `app`'s repository, its own
/// included.
pub(super) fn products(catalogue: &[Rc<HubApp>], app: &HubApp) -> Vec<String> {
    let mut names: Vec<_> = catalogue
        .iter()
        .filter(|other| same_repo(other, app))
        .map(|other| other.name.clone())
        .collect();
    if !names.contains(&app.name) {
        names.push(app.name.clone());
    }
    names
}

/// The catalogue entry `app` updates from. Several can fit when they share a
/// repository: the one with the app's own name wins.
fn hub_for(catalogue: &[Rc<HubApp>], app: &AppImageApp) -> Option<Rc<HubApp>> {
    let UpdateSource::GitHub { owner, repo, .. } = parse_update_source(&app.update_source) else {
        return None;
    };
    let siblings: Vec<_> = catalogue
        .iter()
        .filter(|hub| hub.github.0.eq_ignore_ascii_case(&owner))
        .filter(|hub| hub.github.1.eq_ignore_ascii_case(&repo))
        .collect();
    let products: Vec<_> = siblings.iter().map(|hub| hub.name.as_str()).collect();
    let app_only = std::slice::from_ref(app);
    siblings
        .iter()
        .filter(|hub| installed_app(hub, &products, app_only).is_some())
        .min_by_key(|hub| {
            (
                hub.name != app.name,
                !hub.name.eq_ignore_ascii_case(&app.name),
            )
        })
        .map(|hub| Rc::clone(hub))
}

/// Every installed app once, then every catalogue entry that is not
/// installed. `origin` is the `repo_key` an app is known to come from.
pub(super) fn store_apps(
    catalogue: &[Rc<HubApp>],
    installed: Vec<AppImageApp>,
    origin: impl Fn(&AppImageApp) -> Option<String>,
) -> Vec<StoreApp> {
    let mut apps: Vec<_> = installed
        .into_iter()
        .map(|app| {
            let by_origin = origin(&app)
                .and_then(|key| catalogue.iter().find(|hub| repo_key(hub) == key).cloned());
            StoreApp {
                hub: by_origin.or_else(|| hub_for(catalogue, &app)),
                installed: Some(app),
            }
        })
        .collect();
    // Some apps are in the catalogue twice, as "Name" and "name".
    let key = |hub: &HubApp| repo_key(hub).to_lowercase();
    let taken: HashSet<_> = apps
        .iter()
        .filter_map(|app| app.hub.as_deref().map(key))
        .collect();
    let rest = catalogue.iter().filter(|hub| !taken.contains(&key(hub)));
    apps.extend(rest.map(|hub| StoreApp {
        installed: None,
        hub: Some(hub.clone()),
    }));
    apps
}

pub(super) fn version(app: &AppImageApp) -> &str {
    if app.version.is_empty() {
        "Version unknown"
    } else {
        &app.version
    }
}

/// The line under a card's name: its author, else its categories, else its repository.
pub(super) fn developer(app: &HubApp) -> String {
    if let Some(author) = &app.author {
        return author.clone();
    }
    if !app.categories.is_empty() {
        return app.categories.join(", ");
    }
    let (owner, repo) = &app.github;
    format!("{owner}/{repo}")
}

pub(super) fn update_source_label(update_source: &str) -> String {
    match parse_update_source(update_source) {
        UpdateSource::None => "No update source".to_string(),
        UpdateSource::Embedded(_) => "Embedded updates".to_string(),
        UpdateSource::GitHub { owner, repo, .. } => format!("GitHub · {owner}/{repo}"),
    }
}

pub(super) fn is_github(app: &AppImageApp) -> bool {
    matches!(
        parse_update_source(&app.update_source),
        UpdateSource::GitHub { .. }
    )
}
