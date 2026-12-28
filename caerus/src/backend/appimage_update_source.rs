// SPDX-License-Identifier: GPL-3.0-or-later
//! The `X-Caerus-UpdateSource` string model, and matching release asset
//! filenames against a glob pattern.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateSource {
    None,
    Embedded(String),
    GitHub {
        owner: String,
        repo: String,
        /// The release tag this AppImage pins to, or `"latest"` when it
        /// isn't pinned. Many AppImages embed a fixed tag such as
        /// `continuous`, which GitHub's `/releases/latest` endpoint — which
        /// excludes pre-releases — would never return; those must be
        /// queried through `/releases/tags/{tag}` instead.
        tag: String,
        asset_glob: String,
    },
}

/// Parses the `X-Caerus-UpdateSource` string format: empty -> `None`;
/// `embedded:<rest>` -> `Embedded(rest)`; `github:<owner>/<repo>@<tag>:<glob>`
/// -> `GitHub{..}`. Anything else unparsable also becomes `None`.
pub fn parse_update_source(stored: &str) -> UpdateSource {
    if stored.is_empty() {
        return UpdateSource::None;
    }
    if let Some(rest) = stored.strip_prefix("embedded:") {
        return UpdateSource::Embedded(rest.to_string());
    }
    if let Some(rest) = stored.strip_prefix("github:") {
        if let Some((owner_repo_tag, asset_glob)) = rest.split_once(':') {
            let (owner_repo, tag) = owner_repo_tag
                .split_once('@')
                .map_or((owner_repo_tag, "latest"), |(or, t)| (or, t));
            if let Some((owner, repo)) = owner_repo.split_once('/') {
                return UpdateSource::GitHub {
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                    tag: tag.to_string(),
                    asset_glob: asset_glob.to_string(),
                };
            }
        }
    }
    UpdateSource::None
}

/// Inverse of `parse_update_source`; round-trips.
pub fn format_update_source(source: &UpdateSource) -> String {
    match source {
        UpdateSource::None => String::new(),
        UpdateSource::Embedded(raw) => format!("embedded:{raw}"),
        UpdateSource::GitHub {
            owner,
            repo,
            tag,
            asset_glob,
        } => format!("github:{owner}/{repo}@{tag}:{asset_glob}"),
    }
}

/// Interprets an `.upd_info` string. A `gh-releases-zsync|owner|repo|tag|pattern`
/// value becomes `GitHub { owner, repo, tag, asset_glob: pattern }` with a
/// trailing `.zsync` stripped from `pattern` (that pattern matches the
/// `.zsync` sibling filename, not the release asset directly). Anything
/// else — including a bare `zsync|<url>` string and any other transport —
/// becomes `Embedded(raw)` unchanged.
pub fn embedded_info_to_source(raw: &str) -> UpdateSource {
    if let Some(rest) = raw.strip_prefix("gh-releases-zsync|") {
        let parts: Vec<&str> = rest.split('|').collect();
        if let [owner, repo, tag, pattern] = parts[..] {
            let asset_glob = pattern.strip_suffix(".zsync").unwrap_or(pattern);
            return UpdateSource::GitHub {
                owner: owner.to_string(),
                repo: repo.to_string(),
                tag: tag.to_string(),
                asset_glob: asset_glob.to_string(),
            };
        }
    }
    UpdateSource::Embedded(raw.to_string())
}

/// `*`-only glob: splits `pattern` on `*` and requires the parts to appear
/// in `name` in order, anchored at the start/end unless `pattern` itself
/// starts/ends with `*`.
pub fn glob_matches(pattern: &str, name: &str) -> bool {
    if pattern.is_empty() {
        return name.is_empty();
    }
    let anchored_start = !pattern.starts_with('*');
    let anchored_end = !pattern.ends_with('*');
    let parts: Vec<&str> = pattern.split('*').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return true; // pattern was made entirely of '*'
    }
    let last_idx = parts.len() - 1;

    let mut pos = 0usize;
    for (i, part) in parts.iter().enumerate() {
        if i == last_idx && anchored_end {
            if part.len() > name.len() - pos || !name.ends_with(*part) {
                return false;
            }
            if i == 0 && anchored_start && pos != name.len() - part.len() {
                return false;
            }
            return true;
        }
        let Some(found) = name[pos..].find(part) else {
            return false;
        };
        if i == 0 && anchored_start && found != 0 {
            return false;
        }
        pos += found + part.len();
    }
    true
}

/// Returns the one `(filename, download_url)` tuple whose filename matches
/// `glob`. Several matches are refused rather than resolved by their order in
/// the release: a release listing more than one architecture would otherwise
/// pick whichever came first.
///
/// When `glob` matches several assets of release `tag`, the one whose own
/// name with the tag's version turned into `*` is exactly `glob` is picked,
/// if only one is: `App-*.AppImage` then picks `App-1.1.AppImage` over
/// `App-1.1-portable.AppImage` (whose pattern is `App-*-portable.AppImage`).
pub fn find_matching_asset<'a>(
    assets: &'a [(String, String)],
    glob: &str,
    tag: &str,
) -> Result<&'a (String, String), String> {
    let matches: Vec<_> = assets
        .iter()
        .filter(|(name, _)| glob_matches(glob, name))
        .collect();
    match matches.as_slice() {
        [] => Err(format!("no release asset matches pattern {glob}")),
        [only] => Ok(only),
        several => {
            use crate::backend::appimage_hub::fallback_pattern;
            let mut exact = several
                .iter()
                .filter(|(name, _)| fallback_pattern(name, tag) == glob);
            match (exact.next(), exact.next()) {
                (Some(only), None) => Ok(only),
                _ => Err(format!(
                    "more than one release asset matches pattern {glob}; \
                     the update information must name exactly one"
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_github_source() {
        let s = UpdateSource::GitHub {
            owner: "me".into(),
            repo: "repo".into(),
            tag: "latest".into(),
            asset_glob: "App-*.AppImage".into(),
        };
        assert_eq!(
            format_update_source(&s),
            "github:me/repo@latest:App-*.AppImage"
        );
        assert!(matches!(
            parse_update_source("github:me/repo@latest:App-*.AppImage"),
            UpdateSource::GitHub { ref owner, ref repo, ref tag, ref asset_glob }
                if owner == "me" && repo == "repo" && tag == "latest" && asset_glob == "App-*.AppImage"
        ));
    }

    #[test]
    fn parse_update_source_defaults_to_latest_tag_without_an_at_sign() {
        assert!(matches!(
            parse_update_source("github:me/repo:App-*.AppImage"),
            UpdateSource::GitHub { ref tag, .. } if tag == "latest"
        ));
    }

    #[test]
    fn gh_releases_zsync_keeps_the_pinned_tag_and_strips_zsync_suffix_from_pattern() {
        let source =
            embedded_info_to_source("gh-releases-zsync|me|repo|continuous|App-*.AppImage.zsync");
        assert!(matches!(
            source,
            UpdateSource::GitHub { ref tag, ref asset_glob, .. }
                if tag == "continuous" && asset_glob == "App-*.AppImage"
        ));
    }

    #[test]
    fn bare_zsync_url_stays_embedded() {
        assert!(matches!(
            embedded_info_to_source("zsync|https://example.com/App.AppImage.zsync"),
            UpdateSource::Embedded(_)
        ));
    }

    #[test]
    fn glob_matches_prefix_and_suffix() {
        assert!(glob_matches(
            "App-*-x86_64.AppImage",
            "App-1.2.3-x86_64.AppImage"
        ));
        assert!(!glob_matches(
            "App-*-x86_64.AppImage",
            "Other-1.2.3-x86_64.AppImage"
        ));
        assert!(glob_matches("*.AppImage", "anything.AppImage"));
    }

    #[test]
    fn find_matching_asset_requires_exactly_one_match() {
        let assets = vec![
            ("checksums.txt".to_string(), "url1".to_string()),
            ("App-1.0-x86_64.AppImage".to_string(), "url2".to_string()),
        ];
        assert_eq!(
            find_matching_asset(&assets, "App-*-x86_64.AppImage", "v1.0")
                .unwrap()
                .1,
            "url2"
        );
        let two = vec![
            ("App-1.0-x86_64.AppImage".to_string(), "a".to_string()),
            ("App-1.0-aarch64.AppImage".to_string(), "b".to_string()),
        ];
        assert!(find_matching_asset(&two, "App-*.AppImage", "v1.0").is_err());
        assert!(find_matching_asset(&two, "Other-*.AppImage", "v1.0").is_err());
    }

    #[test]
    fn several_matches_resolve_to_the_asset_shaped_like_the_pattern() {
        let named = |names: &[&str]| -> Vec<(String, String)> {
            names
                .iter()
                .map(|n| ((*n).to_string(), format!("https://x/{n}")))
                .collect()
        };
        let release = named(&["App-1.1.AppImage", "App-1.1-portable.AppImage"]);
        assert_eq!(
            find_matching_asset(&release, "App-*.AppImage", "v1.1")
                .unwrap()
                .0,
            "App-1.1.AppImage"
        );
        // A pattern neither asset is shaped like stays ambiguous.
        let both = named(&["App-1.1.AppImage", "App-1.1.AppImage.zsync"]);
        assert!(find_matching_asset(&both, "App-*", "v1.1").is_err());
    }
}
