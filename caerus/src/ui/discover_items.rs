// SPDX-License-Identifier: GPL-3.0-or-later
//! One list of applications from every source Discover shows: system packages,
//! Flatpaks and AppImages. No GTK, so it compiles in every feature set.

use std::collections::HashMap;
use std::path::PathBuf;

/// Declared in order of preference: it decides the default offer and how
/// entries of one name sort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Source {
    System,
    Flatpak,
    AppImage,
}

impl Source {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Source::System => "System",
            Source::Flatpak => "Flatpak",
            Source::AppImage => "AppImage",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FlatpakKey {
    pub id: String,
    pub arch: String,
    pub branch: String,
    pub remote: String,
}

/// Which AppImage: an installed one by its desktop file, else a catalogue one
/// by its repository key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AppKey {
    Installed(PathBuf),
    Catalogue(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OfferKey {
    System(String),
    Flatpak(FlatpakKey),
    AppImage(AppKey),
}

impl OfferKey {
    pub(crate) fn source(&self) -> Source {
        match self {
            OfferKey::System(_) => Source::System,
            OfferKey::Flatpak(_) => Source::Flatpak,
            OfferKey::AppImage(_) => Source::AppImage,
        }
    }
}

/// One way to get an application.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Offer {
    pub key: OfferKey,
    pub installed: bool,
    pub chip: Option<(&'static str, &'static str)>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Icon {
    Package {
        package: String,
        desktop: &'static str,
    },
    Flatpak {
        id: String,
        file: Option<PathBuf>,
    },
    Hub(String),
    File(PathBuf),
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub name: String,
    pub developer: String,
    pub summary: String,
    pub category: &'static str,
    pub icon: Icon,
    pub offers: Vec<Offer>,
}

/// Joins the three lists. Names never join anything, so two different programs
/// cannot become one entry: Flatpaks join each other by ID, and a system entry
/// only through the ID `flatpak_id` gives for it. The result keeps the
/// system entries in order, then the other Flatpaks, then the AppImages.
pub(super) fn merge(
    system: Vec<Entry>,
    flatpak: Vec<Entry>,
    appimage: Vec<Entry>,
    flatpak_id: impl Fn(&Entry) -> Option<&'static str>,
) -> Vec<Entry> {
    let mut groups: Vec<Option<Entry>> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for mut entry in flatpak {
        let id = entry.offers.iter().find_map(|offer| match &offer.key {
            OfferKey::Flatpak(key) => Some(key.id.clone()),
            _ => None,
        });
        let offers = std::mem::take(&mut entry.offers);
        let index = match id {
            Some(id) => *by_id.entry(id).or_insert(groups.len()),
            None => groups.len(),
        };
        if index == groups.len() {
            groups.push(Some(entry));
        }
        if let Some(group) = &mut groups[index] {
            add_offers(&mut group.offers, offers);
        }
    }

    let mut merged = system;
    for entry in &mut merged {
        // The first system entry with an ID takes its Flatpaks.
        let group = flatpak_id(entry)
            .and_then(|id| by_id.get(id))
            .and_then(|&index| groups[index].take());
        if let Some(group) = group {
            add_offers(&mut entry.offers, group.offers);
        }
    }
    merged.extend(groups.into_iter().flatten());
    merged.extend(appimage);
    merged
}

/// Adds `more`, keeping one offer for each key.
fn add_offers(offers: &mut Vec<Offer>, more: Vec<Offer>) {
    for offer in more {
        match offers.iter_mut().find(|have| have.key == offer.key) {
            // The installed copy's chip is the one that says so.
            Some(have) if offer.installed && !have.installed => *have = offer,
            Some(_) => {}
            None => offers.push(offer),
        }
    }
}

/// Where entries of the same name go: by their best source.
fn source_order(entry: &Entry) -> Option<Source> {
    entry.offers.iter().map(|offer| offer.key.source()).min()
}

/// Exact name first, then name prefix, name part, and summary, category or
/// Flatpak ID. A package name counts as a name, though not as a prefix.
pub(super) fn search<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let query = query.trim().to_lowercase();
    let mut found: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let order = source_order(entry)?;
            let name = entry.name.to_lowercase();
            let packages: Vec<_> = entry
                .offers
                .iter()
                .filter_map(|offer| match &offer.key {
                    OfferKey::System(package) => Some(package.to_lowercase()),
                    _ => None,
                })
                .collect();
            let rank = if name == query || packages.contains(&query) {
                0
            } else if name.starts_with(&query) {
                1
            } else if name.contains(&query) || packages.iter().any(|p| p.contains(&query)) {
                2
            } else if entry.summary.to_lowercase().contains(&query)
                || entry.category.to_lowercase().contains(&query)
                || entry.offers.iter().any(|offer| match &offer.key {
                    OfferKey::Flatpak(key) => key.id.to_lowercase().contains(&query),
                    _ => false,
                })
            {
                3
            } else {
                return None;
            };
            Some(((rank, name, order), entry))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found.into_iter().map(|(_, entry)| entry).collect()
}

/// The installed Flatpaks and AppImages, by name. Packages have a list of their
/// own, with a filter for this.
pub(super) fn installed(entries: &[Entry]) -> Vec<&Entry> {
    let mut found: Vec<_> = entries
        .iter()
        .filter(|entry| {
            let mut offers = entry.offers.iter();
            offers.any(|offer| offer.installed && offer.key.source() != Source::System)
        })
        .collect();
    found.sort_by_cached_key(|entry| (entry.name.to_lowercase(), source_order(entry)));
    found
}

/// The offer to preselect: installed, else System, else Flatpak, else AppImage.
/// Between equals the first listed wins, so callers list the preferred remote
/// and branch first.
pub(super) fn default_offer(entry: &Entry) -> Option<&Offer> {
    let offers = entry.offers.iter();
    offers.min_by_key(|offer| (!offer.installed, offer.key.source()))
}

/// The first row with one of an application's categories wins, so the more
/// specific ones come first.
const CATEGORY_TABLE: &[(&[&str], &str)] = &[
    (&["WebBrowser"], "Web"),
    (
        &[
            "Email",
            "Chat",
            "InstantMessaging",
            "IRCClient",
            "VideoConference",
        ],
        "Mail & communication",
    ),
    (&["News", "Feed"], "News & podcasts"),
    (&["Finance"], "Finance"),
    (&["TextEditor"], "Editors"),
    (&["Emulator"], "Emulation"),
    (&["Photography"], "Photography"),
    (&["TerminalEmulator"], "Terminals"),
    (&["Accessibility"], "Accessibility"),
    (&["Security"], "Security & privacy"),
    (
        &["Archiving", "FileManager", "FileTransfer", "P2P"],
        "Files & storage",
    ),
    (&["Engineering", "Electronics"], "CAD & engineering"),
    (&["Calendar", "ProjectManagement"], "Notes & planning"),
    (&["Office"], "Office & documents"),
    (&["Graphics"], "Graphics"),
    (&["Game"], "Games"),
    (&["Audio", "Music"], "Sound"),
    (&["Video", "AudioVideo"], "Video"),
    (&["Development"], "Development"),
    (&["Education"], "Education"),
    (&["Science", "Math"], "Science & mathematics"),
    (&["Network"], "Network"),
    (&["DesktopSettings", "Settings"], "Desktop & appearance"),
    (&["System", "Utility"], "Utilities"),
];

/// Discover's category for freedesktop categories; "Uncategorized" when none fits.
pub(super) fn category_of(categories: &[String]) -> &'static str {
    CATEGORY_TABLE
        .iter()
        .find(|(freedesktop, _)| categories.iter().any(|c| freedesktop.contains(&c.as_str())))
        .map_or("Uncategorized", |&(_, discover)| discover)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::catalog::CATEGORIES;
    use std::path::PathBuf;

    fn entry(name: &str, offers: Vec<Offer>) -> Entry {
        Entry {
            name: name.into(),
            developer: String::new(),
            summary: String::new(),
            category: "Utilities",
            icon: Icon::None,
            offers,
        }
    }

    fn offer(key: OfferKey, installed: bool) -> Offer {
        Offer {
            key,
            installed,
            chip: None,
        }
    }

    fn system(name: &str) -> Entry {
        let mut entry = entry(
            name,
            vec![offer(OfferKey::System(name.to_lowercase()), false)],
        );
        entry.icon = Icon::Package {
            package: name.to_lowercase(),
            desktop: "",
        };
        entry
    }

    fn flatpak_key(id: &str, remote: &str, branch: &str) -> OfferKey {
        OfferKey::Flatpak(FlatpakKey {
            id: id.into(),
            arch: "x86_64".into(),
            branch: branch.into(),
            remote: remote.into(),
        })
    }

    fn flatpak_from(name: &str, id: &str, remote: &str, branch: &str) -> Entry {
        let mut entry = entry(name, vec![offer(flatpak_key(id, remote, branch), false)]);
        entry.icon = Icon::Flatpak {
            id: id.into(),
            file: None,
        };
        entry
    }

    fn flatpak(name: &str, id: &str) -> Entry {
        flatpak_from(name, id, "flathub", "stable")
    }

    fn appimage(name: &str, key: AppKey) -> Entry {
        let mut entry = entry(name, vec![offer(OfferKey::AppImage(key), false)]);
        entry.icon = Icon::Hub(name.into());
        entry
    }

    fn catalogued(name: &str) -> Entry {
        appimage(name, AppKey::Catalogue(name.into()))
    }

    fn sources(entry: &Entry) -> Vec<Source> {
        entry.offers.iter().map(|o| o.key.source()).collect()
    }

    fn names<'a>(entries: &[&'a Entry]) -> Vec<&'a str> {
        entries.iter().map(|e| e.name.as_str()).collect()
    }

    const ALL: [Source; 3] = [Source::System, Source::Flatpak, Source::AppImage];

    #[test]
    fn only_an_id_joins_system_and_flatpak() {
        let apart = merge(
            vec![system("VICE")],
            vec![flatpak("VICE", "net.sf.VICE")],
            Vec::new(),
            |_| None,
        );
        assert_eq!(apart.len(), 2);

        let mut remote = flatpak("Vice (Flathub)", "net.sf.VICE");
        remote.summary = "from the remote".into();
        let joined = merge(vec![system("VICE")], vec![remote], Vec::new(), |_| {
            Some("net.sf.VICE")
        });
        assert_eq!(joined.len(), 1);
        assert_eq!(sources(&joined[0]), [Source::System, Source::Flatpak]);
        // The system entry's own description of the app wins.
        assert_eq!(joined[0].name, "VICE");
        assert_eq!(joined[0].summary, "");
        assert_eq!(joined[0].icon, system("VICE").icon);
    }

    #[test]
    fn an_id_without_its_flatpak_joins_nothing() {
        let entries = merge(
            vec![system("VICE")],
            vec![flatpak("VICE", "org.other.VICE")],
            Vec::new(),
            |_| Some("net.sf.VICE"),
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(sources(&entries[0]), [Source::System]);
    }

    #[test]
    fn one_flatpak_id_is_one_entry() {
        let entries = merge(
            Vec::new(),
            vec![
                flatpak_from("A", "org.a.A", "flathub", "stable"),
                flatpak_from("A", "org.a.A", "beta", "beta"),
                flatpak_from("A", "org.a.A", "flathub", "stable"),
            ],
            Vec::new(),
            |_| None,
        );
        assert_eq!(entries.len(), 1);
        let keys: Vec<_> = entries[0].offers.iter().map(|o| o.key.clone()).collect();
        assert_eq!(
            keys,
            [
                flatpak_key("org.a.A", "flathub", "stable"),
                flatpak_key("org.a.A", "beta", "beta"),
            ]
        );
    }

    #[test]
    fn a_repeated_offer_stays_installed() {
        let mut installed = flatpak("A", "org.a.A");
        installed.offers[0].installed = true;
        installed.offers[0].chip = Some(("Installed", "success"));
        let entries = merge(
            Vec::new(),
            vec![flatpak("A", "org.a.A"), installed],
            Vec::new(),
            |_| None,
        );
        assert_eq!(entries[0].offers.len(), 1);
        assert!(entries[0].offers[0].installed);
        assert_eq!(entries[0].offers[0].chip, Some(("Installed", "success")));
    }

    #[test]
    fn merged_entries_keep_a_fixed_order() {
        let entries = merge(
            vec![system("Z"), system("B")],
            vec![
                flatpak("Y", "org.y.Y"),
                flatpak("B", "org.b.B"),
                flatpak("C", "org.c.C"),
            ],
            vec![catalogued("A")],
            |e| (e.name == "B").then_some("org.b.B"),
        );
        let order: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(order, ["Z", "B", "Y", "C", "A"]);
    }

    #[test]
    fn a_flatpak_joins_only_the_first_system_entry_with_its_id() {
        let entries = merge(
            vec![system("Firefox"), system("Firefox ESR")],
            vec![flatpak("Firefox", "org.mozilla.firefox")],
            Vec::new(),
            |_| Some("org.mozilla.firefox"),
        );
        assert_eq!(entries.len(), 2);
        assert_eq!(sources(&entries[0]), [Source::System, Source::Flatpak]);
        assert_eq!(sources(&entries[1]), [Source::System]);
    }

    #[test]
    fn appimages_are_never_joined() {
        let mut file = appimage("Krita", AppKey::Installed(PathBuf::from("/a.desktop")));
        file.icon = Icon::File(PathBuf::from("/a.png"));
        let entries = merge(
            vec![system("Krita")],
            Vec::new(),
            vec![file, catalogued("Krita")],
            |_| Some("org.kde.krita"),
        );
        assert_eq!(entries.len(), 3);
    }

    #[test]
    fn search_puts_same_names_together() {
        let entries = [system("Krita"), system("Krita Tools"), catalogued("Krita")];
        let found = search(&entries, "krita");
        assert_eq!(names(&found), ["Krita", "Krita", "Krita Tools"]);
        assert_eq!(sources(found[0]), [Source::System]);
        assert_eq!(sources(found[1]), [Source::AppImage]);
    }

    #[test]
    fn search_ranks_names_over_descriptions() {
        let mut described = system("Aaa");
        described.summary = "Works with Paint files".into();
        let mut categorised = system("Bbb");
        categorised.category = "Graphics";
        let entries = [
            described,
            system("MyPaint"),
            system("Paint Tool"),
            system("Paint"),
            categorised,
            system("Other"),
        ];
        assert_eq!(
            names(&search(&entries, " PAINT ")),
            ["Paint", "Paint Tool", "MyPaint", "Aaa"]
        );
        assert_eq!(names(&search(&entries, "graphics")), ["Bbb"]);
    }

    #[test]
    fn search_finds_a_system_app_by_its_package_name() {
        let mut web = system("GNOME Web");
        web.offers = vec![
            offer(OfferKey::System("epiphany".into()), false),
            offer(flatpak_key("org.gnome.Browser", "flathub", "stable"), false),
        ];
        let entries = [system("Epiphany Tools"), system("My Epiphany"), web];
        assert_eq!(
            names(&search(&entries, "Epiphany")),
            ["GNOME Web", "Epiphany Tools", "My Epiphany"]
        );
        assert_eq!(names(&search(&entries, "piphan"))[0], "Epiphany Tools");
        assert_eq!(search(&entries, "piphan").len(), 3);
        assert_eq!(search(&entries, "org.gnome.browser").len(), 1);
    }

    #[test]
    fn an_empty_query_lists_every_app_by_name() {
        let entries = [
            system("beta"),
            flatpak("Gamma", "org.g.Gamma"),
            catalogued("Alpha"),
        ];
        assert_eq!(names(&search(&entries, "  ")), ["Alpha", "beta", "Gamma"]);
    }

    #[test]
    fn same_names_are_ordered_by_the_best_source() {
        let mut both = system("Same");
        both.summary = "both".into();
        both.offers
            .push(offer(flatpak_key("org.s.S", "flathub", "stable"), false));
        let entries = [catalogued("Same"), flatpak("Same", "org.o.O"), both];
        let found = search(&entries, "same");
        assert_eq!(found[0].summary, "both");
        assert_eq!(sources(found[2])[0], Source::AppImage);
    }

    #[test]
    fn flatpaks_with_one_id_keep_the_first_listing() {
        let mut first = flatpak("First", "org.a.A");
        first.summary = "first".into();
        let mut second = flatpak_from("Second", "org.a.A", "beta", "beta");
        second.summary = "second".into();
        let entries = merge(Vec::new(), vec![first.clone(), second], Vec::new(), |_| {
            None
        });
        assert_eq!(entries[0].name, "First");
        assert_eq!(entries[0].summary, "first");
        assert_eq!(entries[0].icon, first.icon);
    }

    #[test]
    fn the_first_listed_flatpak_is_preferred() {
        let stable = flatpak_key("org.a.A", "flathub", "stable");
        let beta = flatpak_key("org.a.A", "beta", "beta");
        for (first, second) in [(&stable, &beta), (&beta, &stable)] {
            let app = entry(
                "A",
                vec![offer(first.clone(), false), offer(second.clone(), false)],
            );
            assert_eq!(default_offer(&app).map(|o| &o.key), Some(first));
        }
    }

    #[test]
    fn installed_lists_what_is_not_a_package_by_name() {
        let mut zed = system("zed");
        zed.offers[0].installed = true;
        let mut ant = flatpak("Ant", "org.a.Ant");
        ant.offers[0].installed = true;
        let mut bee = catalogued("bee");
        bee.offers[0].installed = true;
        let entries = [zed, bee, flatpak("Missing", "org.m.M"), ant];
        assert_eq!(names(&installed(&entries)), ["Ant", "bee"]);
    }

    #[test]
    fn the_installed_offer_is_the_default() {
        let mut app = entry(
            "A",
            vec![
                offer(OfferKey::AppImage(AppKey::Catalogue("a".into())), false),
                offer(flatpak_key("org.a.A", "flathub", "stable"), true),
                offer(OfferKey::System("a".into()), false),
            ],
        );
        let chosen = |app: &Entry| default_offer(app).map(|o| o.key.source());
        assert_eq!(chosen(&app), Some(Source::Flatpak));
        app.offers[1].installed = false;
        assert_eq!(chosen(&app), Some(Source::System));
        app.offers.clear();
        assert_eq!(chosen(&app), None);
    }

    #[test]
    fn sources_have_names() {
        assert_eq!(ALL.map(Source::label), ["System", "Flatpak", "AppImage"]);
    }

    #[test]
    fn every_mapped_category_exists() {
        let cases: &[(&str, &str)] = &[
            ("WebBrowser", "Web"),
            ("Email", "Mail & communication"),
            ("Chat", "Mail & communication"),
            ("InstantMessaging", "Mail & communication"),
            ("IRCClient", "Mail & communication"),
            ("VideoConference", "Mail & communication"),
            ("News", "News & podcasts"),
            ("Feed", "News & podcasts"),
            ("Finance", "Finance"),
            ("TextEditor", "Editors"),
            ("Emulator", "Emulation"),
            ("Photography", "Photography"),
            ("TerminalEmulator", "Terminals"),
            ("Accessibility", "Accessibility"),
            ("Security", "Security & privacy"),
            ("Archiving", "Files & storage"),
            ("FileManager", "Files & storage"),
            ("FileTransfer", "Files & storage"),
            ("P2P", "Files & storage"),
            ("Engineering", "CAD & engineering"),
            ("Electronics", "CAD & engineering"),
            ("Calendar", "Notes & planning"),
            ("ProjectManagement", "Notes & planning"),
            ("Office", "Office & documents"),
            ("Graphics", "Graphics"),
            ("Game", "Games"),
            ("Audio", "Sound"),
            ("Music", "Sound"),
            ("Video", "Video"),
            ("AudioVideo", "Video"),
            ("Development", "Development"),
            ("Education", "Education"),
            ("Science", "Science & mathematics"),
            ("Math", "Science & mathematics"),
            ("Network", "Network"),
            ("DesktopSettings", "Desktop & appearance"),
            ("Settings", "Desktop & appearance"),
            ("System", "Utilities"),
            ("Utility", "Utilities"),
            ("NoSuchCategory", "Uncategorized"),
        ];
        let of =
            |list: &[&str]| category_of(&list.iter().map(ToString::to_string).collect::<Vec<_>>());
        for &(freedesktop, discover) in cases {
            assert_eq!(of(&[freedesktop]), discover, "{freedesktop}");
            assert!(CATEGORIES.contains(&discover), "{discover}");
        }
        // The table's order decides, not the order an app lists them in.
        assert_eq!(of(&["Game", "Emulator"]), "Emulation");
        assert_eq!(of(&["AudioVideo", "Audio"]), "Sound");
        assert_eq!(of(&[]), "Uncategorized");
    }
}
