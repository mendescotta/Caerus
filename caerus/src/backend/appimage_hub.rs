//! The AppImageHub catalogue (`appimage.github.io`): parsing, search, cache
//! and installing an app from its latest GitHub release. The feed is
//! untrusted data: its text is only ever shown as plain text.
// Used by the Find view (`ui::appimage_hub_view`), added in a later commit.
#![allow(dead_code)]

use crate::backend::appimage_update::valid_github_name;

/// Shown results per search; the rest are only counted.
pub const RESULT_LIMIT: usize = 100;

const ICON_BASE: &str = "https://appimage.github.io/database/";

/// One catalogue entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubApp {
    pub name: String,
    pub description: String,
    pub categories: Vec<String>,
    pub license: Option<String>,
    /// The first icon's path below the hub's `database/` directory.
    pub icon: Option<String>,
    /// `(owner, repo)` of the app's GitHub repository, when the feed names
    /// a valid one: only these can be installed.
    pub github: Option<(String, String)>,
    pub project_url: Option<String>,
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// `"owner/repo"`, both valid GitHub names.
fn github_repo(url: &str) -> Option<(String, String)> {
    let (owner, repo) = url.trim().split_once('/')?;
    (valid_github_name(owner) && valid_github_name(repo))
        .then(|| (owner.to_owned(), repo.to_owned()))
}

fn parse_app(item: &serde_json::Value) -> Option<HubApp> {
    let name = text(item, "name")?;
    let links: &[serde_json::Value] = item
        .get("links")
        .and_then(|v| v.as_array())
        .map_or(&[], Vec::as_slice);
    let link = |kind: &str| {
        links
            .iter()
            .filter(|l| l.get("type").and_then(|t| t.as_str()) == Some(kind))
            .filter_map(|l| text(l, "url"))
            .next()
    };
    let github = link("GitHub").as_deref().and_then(github_repo);
    let project_url = match &github {
        Some((owner, repo)) => Some(format!("https://github.com/{owner}/{repo}")),
        None => link("Download").filter(|url| url.starts_with("https://")),
    };
    let strings = |key: &str| -> Vec<String> {
        item.get(key)
            .and_then(|v| v.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(HubApp {
        description: text(item, "description").unwrap_or_default(),
        categories: strings("categories"),
        license: text(item, "license"),
        icon: strings("icons").into_iter().next(),
        github,
        project_url,
        name,
    })
}

/// The hub's `feed.json`. Entries without a name are dropped.
pub fn parse_feed(json: &[u8]) -> Result<Vec<HubApp>, String> {
    let value: serde_json::Value = serde_json::from_slice(json)
        .map_err(|e| format!("the AppImageHub catalogue is not valid JSON: {e}"))?;
    let items = value
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or("the AppImageHub catalogue has no list of apps")?;
    Ok(items.iter().filter_map(parse_app).collect())
}

/// Percent-encodes everything but unreserved characters and `/`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A relative path below the hub's database: no scheme, no root, no `..`.
fn safe_icon_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains("://")
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Where the hub serves `app`'s icon, when its path is safe to fetch.
pub fn icon_url(app: &HubApp) -> Option<String> {
    let icon = app.icon.as_deref()?;
    safe_icon_path(icon).then(|| format!("{ICON_BASE}{}", encode_path(icon)))
}

/// Case-insensitive matches for `query`: name matches first, then
/// description, then category; by name within each. Returns at most
/// `limit` of them and the number of all matches.
pub fn search<'a>(apps: &'a [HubApp], query: &str, limit: usize) -> (Vec<&'a HubApp>, usize) {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (Vec::new(), 0);
    }
    let mut ranked: Vec<(u8, String, &HubApp)> = apps
        .iter()
        .filter_map(|app| {
            let name = app.name.to_lowercase();
            let rank = if name.contains(&query) {
                0
            } else if app.description.to_lowercase().contains(&query) {
                1
            } else if app
                .categories
                .iter()
                .any(|c| c.to_lowercase().contains(&query))
            {
                2
            } else {
                return None;
            };
            Some((rank, name, app))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let total = ranked.len();
    (
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, app)| app)
            .collect(),
        total,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, description: &str, categories: &[&str]) -> HubApp {
        HubApp {
            name: name.into(),
            description: description.into(),
            categories: categories.iter().map(ToString::to_string).collect(),
            license: None,
            icon: None,
            github: None,
            project_url: None,
        }
    }

    #[test]
    fn parse_feed_reads_github_and_project_links() {
        let apps = parse_feed(
            br#"{"items":[
                {"name":"App","description":"An app","categories":["Utility"],"license":null,
                 "icons":["App/icons/a.png"],
                 "links":[{"type":"GitHub","url":"me/app"},{"type":"Download","url":"https://example.com/dl"}]},
                {"name":"Plain","links":[{"type":"Download","url":"https://example.com/dl"}]},
                {"name":"Deep","links":[{"type":"GitHub","url":"me/app/extra"}]},
                {"name":"Up","links":[{"type":"GitHub","url":"../x"}]},
                {"description":"no name"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(apps.len(), 4);
        assert_eq!(apps[0].github, Some(("me".into(), "app".into())));
        assert_eq!(
            apps[0].project_url.as_deref(),
            Some("https://github.com/me/app")
        );
        assert_eq!(apps[0].license, None);
        assert_eq!(apps[0].icon.as_deref(), Some("App/icons/a.png"));
        assert_eq!(apps[0].categories, ["Utility"]);
        assert_eq!(apps[1].github, None);
        assert_eq!(
            apps[1].project_url.as_deref(),
            Some("https://example.com/dl")
        );
        assert_eq!(apps[2].github, None);
        assert_eq!(apps[3].github, None);
    }

    #[test]
    fn parse_feed_rejects_non_feed_json() {
        assert!(parse_feed(b"[]").is_err());
        assert!(parse_feed(b"{}").is_err());
        assert!(parse_feed(b"not json").is_err());
    }

    #[test]
    fn icon_url_only_for_safe_relative_paths() {
        let with_icon = |icon: &str| HubApp {
            icon: Some(icon.into()),
            ..app("A", "", &[])
        };
        assert_eq!(
            icon_url(&with_icon("App/icons/a.png")).as_deref(),
            Some("https://appimage.github.io/database/App/icons/a.png")
        );
        for bad in ["/etc/x.png", "App/../../x.png", "https://evil/x.png", ""] {
            assert_eq!(icon_url(&with_icon(bad)), None, "{bad}");
        }
        assert_eq!(icon_url(&app("A", "", &[])), None);
    }

    #[test]
    fn search_ranks_name_then_description_then_category_and_caps() {
        let apps = vec![
            app("Other", "", &["Krita"]),
            app("Painter", "like krita", &[]),
            app("Krita", "", &[]),
            app("Unrelated", "", &[]),
        ];
        let (found, total) = search(&apps, "KRITA", RESULT_LIMIT);
        let names: Vec<_> = found.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Krita", "Painter", "Other"]);
        assert_eq!(total, 3);

        let many: Vec<_> = (0..150)
            .map(|i| app(&format!("tool{i:03}"), "", &[]))
            .collect();
        let (found, total) = search(&many, "tool", 100);
        assert_eq!((found.len(), total), (100, 150));
        assert_eq!(found[0].name, "tool000");

        assert_eq!(search(&apps, "  ", 100).1, 0);
        assert!(search(&apps, "", 100).0.is_empty());
    }
}
