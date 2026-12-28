// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading which repositories are configured.

pub(crate) fn configured_repo_urls() -> std::collections::HashSet<String> {
    // APK: the identifiers apk itself resolved stay in the set (package
    // origins use them), together with the Caerus-owned base URLs.
    #[cfg(feature = "apk")]
    if let Some(resolved) = resolved_apk_repositories() {
        use caerus_core::apk::repository::Repository;
        let mut urls: std::collections::HashSet<String> = resolved.into_iter().collect();
        urls.extend(
            apk_owned_repos()
                .iter()
                .filter_map(|l| Repository::parse(l))
                .map(|repository| repository.url().to_string()),
        );
        return urls;
    }
    scan_configured_repos()
        .into_iter()
        .map(|(url, _, _)| url)
        .collect()
}

pub(super) fn scan_configured_repos() -> Vec<(String, bool, bool)> {
    if is_apk_backend() {
        #[cfg(feature = "apk")]
        if let Some(repositories) = resolved_apk_repositories() {
            return merge_apk_repos(repositories, &apk_owned_repos(), &apk_system_repo_lines());
        }
        let mut repos = std::collections::BTreeMap::new();
        for (path, _) in apk_repository_files() {
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            let ours = path.as_path() == apk_owned_file();
            for line in contents.lines().map(str::trim) {
                if line.is_empty() || line.starts_with('#') || line.contains('$') {
                    continue;
                }
                repos.entry(line.to_owned()).or_insert((ours, true));
            }
        }
        return repos
            .into_iter()
            .map(|(url, (editable, enabled))| (url, editable, enabled))
            .collect();
    }
    scan_configured_repos_in("/etc/xbps.d", "/usr/share/xbps.d")
}

fn apk_owned_file() -> &'static std::path::Path {
    std::path::Path::new("/etc/apk/repositories.d/caerus.list")
}

/// Repository lines of the Caerus-owned list (the only ones Caerus edits).
#[cfg_attr(
    not(any(feature = "apk", test)),
    expect(dead_code, reason = "only apk has this list")
)]
pub(super) fn apk_owned_lines(contents: &str) -> Vec<String> {
    contents
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

#[cfg_attr(
    not(feature = "apk"),
    expect(dead_code, reason = "only apk has this list")
)]
fn apk_owned_repos() -> Vec<String> {
    std::fs::read_to_string(apk_owned_file())
        .map(|text| apk_owned_lines(&text))
        .unwrap_or_default()
}

/// Resolved APK repositories (read-only, from the system) plus the
/// Caerus-owned lines (removable). `apk query --fields repositories` prints
/// each v2/v3 repository's BASE URL (database.c `url_printable`, v3.0.0), so
/// a resolved entry is hidden only on an unambiguous match: exactly one owned
/// entry has that base URL and no other configured file names it (the same
/// base could also be a v2 source of the system next to our v3 one). Whole
/// URLs are compared after trimming trailing slashes, never a prefix.
#[cfg(feature = "apk")]
pub(super) fn merge_apk_repos(
    resolved: impl IntoIterator<Item = String>,
    owned: &[String],
    system: &[String],
) -> Vec<(String, bool, bool)> {
    use caerus_core::apk::repository::{is_same, Repository};
    let owned: Vec<_> = owned.iter().filter_map(|l| Repository::parse(l)).collect();
    let system: Vec<_> = system.iter().filter_map(|l| Repository::parse(l)).collect();
    let mut rows: Vec<(String, bool, bool)> = resolved
        .into_iter()
        .filter(|base| {
            let ours = owned.iter().filter(|r| is_same(base, r.url())).count();
            let others = system.iter().filter(|r| is_same(base, r.url())).count();
            !(ours == 1 && others == 0)
        })
        .map(|url| (url, false, true))
        .collect();
    rows.extend(
        owned
            .iter()
            .map(|repository| (repository.line(), true, true)),
    );
    rows.sort();
    rows.dedup_by(|a, b| a.0 == b.0);
    rows
}

/// Repository lines of every configured file except the Caerus-owned one.
#[cfg(feature = "apk")]
fn apk_system_repo_lines() -> Vec<String> {
    apk_repository_files()
        .into_iter()
        .filter(|(path, _)| path.as_path() != apk_owned_file())
        .filter_map(|(path, _)| std::fs::read_to_string(path).ok())
        .flat_map(|text| text.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect()
}

pub(super) fn scan_configured_repos_in(
    etc_dir: &str,
    vendor_dir: &str,
) -> Vec<(String, bool, bool)> {
    let mut map: std::collections::BTreeMap<String, (bool, bool, bool)> =
        std::collections::BTreeMap::new();
    let mut etc_names: std::collections::HashSet<std::ffi::OsString> =
        std::collections::HashSet::new();
    for (dir, is_etc) in [(etc_dir, true), (vendor_dir, false)] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<_> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|e| e == "conf")
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| !n.starts_with('.'))
            })
            .collect();
        paths.sort();
        for path in paths {
            if let Some(name) = path.file_name() {
                if is_etc {
                    etc_names.insert(name.to_os_string());
                } else if etc_names.contains(name) {
                    continue;
                }
            }
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
            for line in contents.lines() {
                let line = line.trim();
                let repository = line
                    .strip_prefix("repository=")
                    .map(|url| (url, true))
                    .or_else(|| {
                        is_etc
                            .then(|| line.strip_prefix("#repository="))
                            .flatten()
                            .map(|url| (url, false))
                    });
                if let Some((url, enabled)) = repository {
                    let url = url.trim();
                    if !url.is_empty() {
                        let state = map.entry(url.to_string()).or_insert((false, false, false));
                        state.0 |= is_etc;
                        state.1 |= !is_etc;
                        state.2 |= enabled;
                    }
                }
            }
        }
    }
    map.into_iter()
        .map(|(url, (has_etc, has_effective_vendor, enabled))| {
            (url, has_etc && !has_effective_vendor, enabled)
        })
        .collect()
}

#[cfg(feature = "apk")]
fn resolved_apk_repositories() -> Option<std::collections::BTreeSet<String>> {
    let output = std::process::Command::new("apk")
        .args([
            "query",
            "--from",
            "repositories",
            "--fields",
            "repositories",
            "--format",
            "json",
            "*",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let packages: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let mut urls = std::collections::BTreeSet::new();
    for package in packages.as_array()? {
        let Some(repositories) = package
            .get("repositories")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for repository in repositories {
            let Some(url) = repository.as_str() else {
                continue;
            };
            if url != "lib/apk/db/installed" {
                urls.insert(url.to_owned());
            }
        }
    }
    Some(urls)
}

pub(super) fn is_apk_backend() -> bool {
    cfg!(feature = "apk")
}

fn apk_repository_files() -> Vec<(std::path::PathBuf, bool)> {
    let mut paths = Vec::new();
    for (path, vendor) in [
        ("/etc/apk/repositories", false),
        ("/etc/apk/repositories.d", false),
        ("/usr/lib/apk/repositories.d", true),
        ("/usr/share/apk/repositories.d", true),
    ] {
        let path = std::path::Path::new(path);
        if path.is_file() {
            paths.push((path.to_path_buf(), vendor));
        } else if let Ok(entries) = std::fs::read_dir(path) {
            paths.extend(
                entries
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|entry| entry.is_file())
                    // apk reads only `*.list` there (not our lock file).
                    .filter(|entry| entry.extension().is_some_and(|e| e == "list"))
                    .map(|entry| (entry, vendor)),
            );
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    paths
}
