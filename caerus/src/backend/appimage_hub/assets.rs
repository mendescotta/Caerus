// SPDX-License-Identifier: GPL-3.0-or-later
//! Which files of a release belong to an app and run on this computer.
use crate::backend::appimage_update::{picks_exactly, ReleaseAsset};
use crate::backend::appimage_update_source::{format_update_source, UpdateSource};

/// Architecture names in asset file names, by `std::env::consts::ARCH`.
const ARCH_WORDS: &[(&str, &[&str])] = &[
    ("x86_64", &["x86_64", "amd64", "x64"]),
    ("aarch64", &["aarch64", "arm64"]),
    ("arm", &["armhf", "armv7l"]),
    ("x86", &["i386", "i686"]),
];

/// Whether `word` occurs in `text` as a word of its own: not preceded or
/// followed by a letter or digit.
fn contains_word(text: &str, word: &str) -> bool {
    text.match_indices(word)
        .any(|(start, _)| is_word_at(text, start, start + word.len()))
}

/// Whether `text[start..end]` is not preceded or followed by a letter or
/// digit.
fn is_word_at(text: &str, start: usize, end: usize) -> bool {
    let before = text[..start].chars().next_back();
    let after = text[end..].chars().next();
    !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
}

/// The architectures (`std::env::consts::ARCH` names) `name` mentions.
fn named_arches(name: &str) -> Vec<&'static str> {
    let name = name.to_ascii_lowercase();
    ARCH_WORDS
        .iter()
        .filter(|(_, words)| words.iter().any(|word| contains_word(&name, word)))
        .map(|(arch, _)| *arch)
        .collect()
}

/// Whether `name` names an architecture, but not `arch`: a file built for
/// another machine.
pub fn names_other_arch(name: &str, arch: &str) -> bool {
    let named = named_arches(name);
    !named.is_empty() && !named.contains(&arch)
}

/// Whether `name` names any architecture.
pub fn names_an_arch(name: &str) -> bool {
    !named_arches(name).is_empty()
}

/// The release's AppImages that can run on `arch`: those naming it, and
/// those naming no architecture at all.
pub fn candidate_assets<'a>(assets: &'a [ReleaseAsset], arch: &str) -> Vec<&'a ReleaseAsset> {
    assets
        .iter()
        .filter(|asset| {
            asset.name.to_ascii_lowercase().ends_with(".appimage")
                && !names_other_arch(&asset.name, arch)
        })
        .collect()
}

/// A pattern for later releases of `asset_name`: each whole-word occurrence
/// of the tag's version (the tag without a leading `v`), possibly written
/// with a `v` before it, becomes `*` (the `v` is kept).
pub fn fallback_pattern(asset_name: &str, tag: &str) -> String {
    let version = tag
        .strip_prefix(['v', 'V'])
        .filter(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        .unwrap_or(tag);
    if version.is_empty() {
        return asset_name.to_owned();
    }
    let mut out = String::new();
    let mut copied = 0;
    for (start, _) in asset_name.match_indices(version) {
        let end = start + version.len();
        // `v1.2.3` counts as the version too, if the `v` starts a word.
        let v_start = asset_name[..start]
            .strip_suffix(['v', 'V'])
            .map_or(start, str::len);
        let whole = is_word_at(asset_name, start, end)
            || (v_start < start && is_word_at(asset_name, v_start, end));
        if start < copied || !whole {
            continue;
        }
        out.push_str(&asset_name[copied..start]);
        out.push('*');
        copied = end;
    }
    out.push_str(&asset_name[copied..]);
    out
}

/// The update source recorded for an app installed from the hub.
/// `release_assets` are the names of every asset of the release. The
/// version-derived pattern is kept when an update check on `arch` would
/// pick exactly this asset with it (see `find_matching_asset`); otherwise
/// the exact name is kept, which matches no later release.
pub fn fallback_source(
    owner: &str,
    repo: &str,
    asset_name: &str,
    tag: &str,
    release_assets: &[&str],
    arch: &str,
) -> String {
    let pattern = fallback_pattern(asset_name, tag);
    let ambiguous = !picks_exactly(&pattern, asset_name, release_assets, tag, arch);
    format_update_source(&UpdateSource::GitHub {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        tag: "latest".to_owned(),
        asset_glob: if ambiguous {
            asset_name.to_owned()
        } else {
            pattern
        },
    })
}

/// A product name as it shows up in file names: lowercase letters and
/// digits only (`Player432Hz-3.0` → `player432hz30`).
fn product_word(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A feed entry's name as a product word, without a trailing version
/// (`Player432Hz-3.0` is the hub's entry for version 3 of `Player432Hz`,
/// whose files are `Player432Hz-3.1-…`).
pub(super) fn name_word(name: &str) -> String {
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let name = match trimmed.strip_suffix(['-', '_', ' ']) {
        Some(base) if trimmed.len() < name.len() && !base.is_empty() => base,
        _ => name,
    };
    product_word(name)
}

/// Whether the release file (or pattern) `file` belongs to the product
/// `name`, one of the feed entries `products` that share its repository
/// (`name` included). Some repositories publish several products
/// (`Converter432Hz` and `Player432Hz-3.0`; `Firefox` and `Firefox_ESR`):
/// a file belongs to the products with the longest name it contains. A file
/// naming none of them, or a repository with one product, belongs to all.
pub fn belongs_to(file: &str, name: &str, products: &[&str]) -> bool {
    let file = product_word(file);
    let longest = |names: &mut dyn Iterator<Item = &str>| {
        names
            .map(name_word)
            .filter(|word| !word.is_empty() && file.contains(word.as_str()))
            .map(|word| word.len())
            .max()
    };
    match longest(&mut products.iter().copied()) {
        None => true,
        Some(best) => longest(&mut std::iter::once(name)) == Some(best),
    }
}

/// The candidates that belong to `name` among `products` (see
/// `belongs_to`); all of them when none does, so a product whose files
/// carry another name can still be installed.
pub fn product_assets<'a>(
    candidates: &[&'a ReleaseAsset],
    name: &str,
    products: &[&str],
) -> Vec<&'a ReleaseAsset> {
    let own: Vec<_> = candidates
        .iter()
        .copied()
        .filter(|asset| belongs_to(&asset.name, name, products))
        .collect();
    if own.is_empty() {
        candidates.to_vec()
    } else {
        own
    }
}
