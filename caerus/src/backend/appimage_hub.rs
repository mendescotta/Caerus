//! The AppImageHub catalogue (`appimage.github.io`): parsing, search, cache
//! and installing an app from its latest GitHub release. The feed is
//! untrusted data: its text is only ever shown as plain text.

use crate::backend::app_sections::section;
use crate::backend::appimage::{
    extraction_runs_the_appimage, integrate_download, unique_scratch_dir, AppImageApp, ScratchGuard,
};
use crate::backend::appimage_update::{
    download_verified, picks_exactly, valid_github_name, ReleaseAsset, UpdateProgress,
};
use crate::backend::appimage_update_source::{
    format_update_source, parse_update_source, UpdateSource,
};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

/// Shown results per search; the rest are only counted.
pub const RESULT_LIMIT: usize = 100;

const ICON_BASE: &str = "https://appimage.github.io/database/";

/// One catalogue entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubApp {
    pub name: String,
    pub description: String,
    pub categories: Vec<String>,
    /// The first author the feed names.
    pub author: Option<String>,
    pub license: Option<String>,
    /// The first icon's path below the hub's `database/` directory.
    pub icon: Option<String>,
    /// `(owner, repo)` of the app's GitHub repository, when the feed names
    /// a valid one: only these can be installed.
    pub github: Option<(String, String)>,
    pub project_url: Option<String>,
}

/// A feed string without NUL characters: JSON allows `\u0000`, but GTK
/// takes C strings, and glib's conversion panics on (or truncates at) an
/// interior NUL. Empty or blank strings are dropped.
fn clean(s: &str) -> Option<String> {
    let s = s.trim();
    let s = if s.contains('\0') {
        s.replace('\0', "")
    } else {
        s.to_owned()
    };
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    clean(value.get(key)?.as_str()?)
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
                    .filter_map(clean)
                    .collect()
            })
            .unwrap_or_default()
    };
    Some(HubApp {
        description: text(item, "description")
            .map(|html| plain_text(&html))
            .unwrap_or_default(),
        categories: strings("categories"),
        author: item
            .get("authors")
            .and_then(|v| v.as_array())
            .and_then(|authors| authors.iter().find_map(|a| text(a, "name"))),
        license: text(item, "license"),
        icon: strings("icons").into_iter().next(),
        github,
        project_url,
        name,
    })
}

/// The feed's descriptions are HTML snippets (`<p>`, `<ul><li>`): their text
/// only, with tags dropped, common entities decoded and whitespace
/// collapsed. Nothing is ever interpreted as markup.
fn plain_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    // Once no `>` follows, none follows any later `<` either: searching
    // again at each one would be quadratic in a malformed description.
    let mut closing_left = true;
    while let Some(c) = rest.chars().next() {
        if c == '<' && closing_left {
            let after = &rest[1..];
            let starts_tag = after
                .chars()
                .next()
                .is_some_and(|n| n == '/' || n.is_ascii_alphabetic());
            if starts_tag {
                match after.find('>') {
                    Some(end) => {
                        out.push(' ');
                        rest = &after[end + 1..];
                        continue;
                    }
                    None => closing_left = false,
                }
            }
        } else if c == '&' {
            if let Some((decoded, len)) = entity(rest) {
                out.push(decoded);
                rest = &rest[len..];
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The character `text` starts with as an HTML entity, and its length.
fn entity(text: &str) -> Option<(char, usize)> {
    // Entity names are short ASCII: look for `;` among the next few
    // characters (not bytes, which could split a multi-byte one).
    let end = text.char_indices().take(12).find(|&(_, c)| c == ';')?.0;
    let name = &text[1..end];
    let decoded = match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        _ => {
            let code = name.strip_prefix('#')?;
            let value = match code.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => code.parse().ok()?,
            };
            char::from_u32(value).filter(|c| !c.is_control() || c.is_whitespace())?
        }
    };
    Some((decoded, end + 1))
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

/// The feed's location.
/// The section an app is listed under on the Explore page.
pub const OTHER_SECTION: &str = "Other";

/// The Flathub-style section of `app`, or [`OTHER_SECTION`] when its
/// categories fit none.
pub fn hub_section(app: &HubApp) -> &'static str {
    section(&app.categories).unwrap_or(OTHER_SECTION)
}

/// The apps of section `name`, by name.
pub fn in_section<'a>(apps: &'a [HubApp], name: &str) -> Vec<&'a HubApp> {
    let mut found: Vec<_> = apps.iter().filter(|app| hub_section(app) == name).collect();
    found.sort_by_cached_key(|app| app.name.to_lowercase());
    found
}

/// Whether `app` is presentable in the spotlight: installable, with an icon
/// and a description.
fn spotlight_worthy(app: &HubApp) -> bool {
    app.github.is_some() && app.icon.is_some() && !app.description.trim().is_empty()
}

/// FNV-1a, so the spotlight is the same on every run of a given day.
fn stable_hash(text: &str, seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Up to `count` presentable apps chosen for `day` (days since the epoch):
/// the same set all day, a different one the next.
pub fn spotlight(apps: &[HubApp], day: u64, count: usize) -> Vec<&HubApp> {
    let mut picks: Vec<_> = apps
        .iter()
        .filter(|app| spotlight_worthy(app))
        .map(|app| (stable_hash(&app.name, day), app))
        .collect();
    picks.sort_by_key(|(hash, _)| *hash);
    picks.into_iter().take(count).map(|(_, app)| app).collect()
}

/// Days since the epoch, for [`spotlight`].
pub fn today() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400)
}

pub const FEED_URL: &str = "https://appimage.github.io/feed.json";
/// A cached feed younger than this is used without fetching it again.
pub const FEED_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
const FEED_FILE: &str = "appimagehub-feed.json";
const ICON_DIR: &str = "appimagehub-icons";
/// Larger icons are refused rather than cached.
const ICON_MAX_BYTES: &str = "2000000";

/// `$XDG_CACHE_HOME/caerus` (or `~/.cache/caerus`). Unlike the scratch
/// directories there is no temporary-directory fallback: a cache in a
/// shared `/tmp` could be planted by another user.
fn cache_dir() -> Option<PathBuf> {
    crate::backend::user_dirs::xdg_home("XDG_CACHE_HOME", ".cache").map(|dir| dir.join("caerus"))
}

/// What the cache holds.
#[derive(Debug)]
pub enum Cached {
    /// Younger than `FEED_MAX_AGE`, which it reaches after the duration.
    Fresh(Vec<HubApp>, Duration),
    /// Older than `FEED_MAX_AGE`: shown while a newer one is fetched.
    Stale(Vec<HubApp>),
    Missing,
}

pub fn load_cached() -> Cached {
    match cache_dir() {
        Some(dir) => load_cached_in(&dir, SystemTime::now()),
        None => Cached::Missing,
    }
}

fn load_cached_in(dir: &Path, now: SystemTime) -> Cached {
    let path = dir.join(FEED_FILE);
    let (Ok(bytes), Ok(meta)) = (std::fs::read(&path), std::fs::metadata(&path)) else {
        return Cached::Missing;
    };
    let Ok(apps) = parse_feed(&bytes) else {
        return Cached::Missing;
    };
    // A copy dated more than a minute ahead (saved while the clock was
    // wrong) has an unknown age: treat it as stale, or it would never be
    // fetched again until the clock caught up.
    let age = match meta.modified().map(|modified| now.duration_since(modified)) {
        Ok(Ok(age)) => age,
        Ok(Err(ahead)) if ahead.duration() <= Duration::from_secs(60) => Duration::ZERO,
        _ => FEED_MAX_AGE,
    };
    if age < FEED_MAX_AGE {
        Cached::Fresh(apps, FEED_MAX_AGE - age)
    } else {
        Cached::Stale(apps)
    }
}

/// `curl` for the hub: HTTPS only, bounded in time.
fn curl() -> Command {
    let mut command = Command::new("curl");
    command
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "15",
            "--max-time",
            "120",
        ])
        .stdin(Stdio::null());
    command
}

/// Downloads `url` to `dest` through a temporary file beside it, which
/// `accept` must approve before it replaces `dest`.
/// A partial-download path next to `dest`, unique to this call: two
/// downloads of the same file (from this process or another) never share it.
fn partial_path(dest: &Path) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download");
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    dest.with_file_name(format!(".{name}.part-{}-{n}", std::process::id()))
}

fn download_replacing(
    url: &str,
    dest: &Path,
    extra_args: &[&str],
    accept: impl FnOnce(&[u8]) -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let dir = dest.parent().ok_or("the cache path has no directory")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    let tmp = partial_path(dest);
    let status = curl()
        .args(extra_args)
        .arg("-o")
        .arg(&tmp)
        .arg("--")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("could not run curl: {e}"))?;
    let result = (|| {
        if !status.success() {
            return Err(format!("could not download {url}"));
        }
        let bytes = std::fs::read(&tmp).map_err(|e| format!("could not read the download: {e}"))?;
        accept(&bytes)?;
        std::fs::rename(&tmp, dest)
            .map_err(|e| format!("could not save {}: {e}", dest.display()))?;
        Ok(bytes)
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Downloads the catalogue and, when it parses, replaces the cache with it.
/// A download that does not parse leaves the cache as it was.
pub fn fetch_feed() -> Result<Vec<HubApp>, String> {
    match cache_dir() {
        Some(dir) => {
            let bytes = download_replacing(FEED_URL, &dir.join(FEED_FILE), &[], |bytes| {
                parse_feed(bytes).map(drop)
            })?;
            parse_feed(&bytes)
        }
        None => {
            let output = curl()
                .arg("--")
                .arg(FEED_URL)
                .output()
                .map_err(|e| format!("could not run curl: {e}"))?;
            if !output.status.success() {
                return Err(format!("could not download {FEED_URL}"));
            }
            parse_feed(&output.stdout)
        }
    }
}

/// The cache file name for the icon at `path`: the path's SHA-256, plus its
/// extension when that is one GTK should load by name.
fn icon_file_name(path: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(path.as_bytes());
    let mut name: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    let extension = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| matches!(ext.as_str(), "png" | "svg" | "xpm"));
    if let Some(extension) = extension {
        name.push('.');
        name.push_str(&extension);
    }
    name
}

/// `app`'s icon file, downloaded into the cache first when missing.
pub fn cached_icon(app: &HubApp) -> Result<PathBuf, String> {
    let url = icon_url(app).ok_or("this app has no usable icon")?;
    let dir = cache_dir()
        .ok_or("there is no cache directory")?
        .join(ICON_DIR);
    let path = dir.join(icon_file_name(app.icon.as_deref().unwrap_or_default()));
    if path.is_file() {
        return Ok(path);
    }
    download_replacing(&url, &path, &["--max-filesize", ICON_MAX_BYTES], |bytes| {
        if bytes.is_empty() {
            Err("the icon is empty".to_string())
        } else {
            Ok(())
        }
    })?;
    Ok(path)
}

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

/// Whether `a` and `b` name the same GitHub repository.
pub fn same_repo(a: &HubApp, b: &HubApp) -> bool {
    match (&a.github, &b.github) {
        (Some((ao, ar)), Some((bo, br))) => {
            ao.eq_ignore_ascii_case(bo) && ar.eq_ignore_ascii_case(br)
        }
        _ => false,
    }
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
fn name_word(name: &str) -> String {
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

/// The integrated app that updates from `app`'s repository, if any. When
/// the repository publishes several of the feed's `products`, only an app
/// whose recorded asset pattern belongs to `app` counts.
pub fn installed_app<'a>(
    app: &HubApp,
    products: &[&str],
    integrated: &'a [AppImageApp],
) -> Option<&'a AppImageApp> {
    let (owner, repo) = app.github.as_ref()?;
    integrated.iter().find(|installed| {
        matches!(
            parse_update_source(&installed.update_source),
            UpdateSource::GitHub { owner: o, repo: r, asset_glob, .. }
                if o.eq_ignore_ascii_case(owner)
                    && r.eq_ignore_ascii_case(repo)
                    && belongs_to(&asset_glob, &app.name, products)
        )
    })
}

/// A downloaded, verified hub AppImage that can only be read by running it.
pub enum PreparedInstall {
    Installed(AppImageApp),
    NeedsRuntimeConsent(StagedInstall),
}

/// Keeps the verified download alive while the user decides.
pub struct StagedInstall {
    app_name: String,
    asset: ReleaseAsset,
    /// The names of every asset of the release, for choosing the update
    /// source.
    release_assets: Vec<String>,
    path: PathBuf,
    source: String,
    _scratch: ScratchGuard,
}

impl StagedInstall {
    /// What the consent dialog says, in the update dialog's words.
    pub fn detail(&self) -> String {
        let integrity = if self.asset.release.sha256.is_some() {
            "The download matched the release's published SHA-256 digest."
        } else {
            "This release has no published SHA-256 digest."
        };
        format!(
            "Caerus needs to run the downloaded {} release of {} to read its menu entry and \
             icon. It runs with your permissions and can access your files and the network.\n\n{}\n{}",
            self.asset.release.tag, self.app_name, self.asset.release.download_url, integrity
        )
    }

    pub fn install_with_runtime_consent(self) -> Result<AppImageApp, String> {
        let release_assets: Vec<&str> = self.release_assets.iter().map(String::as_str).collect();
        integrate_download(
            &self.path,
            &self.source,
            &release_assets,
            &self.asset.release.tag,
            &self.asset.release.revision,
            true,
        )
    }
}

/// The asset's own file name, so the installed app is named after it. GitHub
/// asset names have no `/`, but the API's answer is not trusted for that.
fn download_name(asset: &ReleaseAsset) -> Result<String, String> {
    let name = asset.name.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." || name.contains('\0') {
        return Err(format!("refusing the release asset name {:?}", asset.name));
    }
    Ok(name.to_owned())
}

/// Downloads `asset` of `app`'s latest release, checks its digest, and
/// integrates it when that needs nothing to run; otherwise returns it
/// staged so the caller can ask before running it.
pub fn prepare_install(
    app: &HubApp,
    asset: &ReleaseAsset,
    release_assets: &[&str],
    progress: &dyn Fn(UpdateProgress),
) -> Result<PreparedInstall, String> {
    let (owner, repo) = app
        .github
        .as_ref()
        .ok_or("this app has no GitHub repository to install from")?;
    let scratch = unique_scratch_dir("caerus-appimage-hub")
        .map_err(|e| format!("could not create a scratch directory: {e}"))?;
    let scratch = ScratchGuard(scratch);
    let path = scratch.0.join(download_name(asset)?);
    download_verified(&asset.release, &path, progress)?;
    let source = fallback_source(
        owner,
        repo,
        &asset.name,
        &asset.release.tag,
        release_assets,
        std::env::consts::ARCH,
    );
    if extraction_runs_the_appimage(&path) {
        progress(UpdateProgress::AwaitingRuntimeConsent);
        return Ok(PreparedInstall::NeedsRuntimeConsent(StagedInstall {
            app_name: app.name.clone(),
            asset: asset.clone(),
            release_assets: release_assets.iter().map(ToString::to_string).collect(),
            path,
            source,
            _scratch: scratch,
        }));
    }
    progress(UpdateProgress::Installing);
    integrate_download(
        &path,
        &source,
        release_assets,
        &asset.release.tag,
        &asset.release.revision,
        false,
    )
    .map(PreparedInstall::Installed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, description: &str, categories: &[&str]) -> HubApp {
        HubApp {
            name: name.into(),
            description: description.into(),
            categories: categories.iter().map(ToString::to_string).collect(),
            author: None,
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
                 "authors":[{"url":"https://example.com"},{"name":" Ada "},{"name":"Bob"}],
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
        // The first author with a name.
        assert_eq!(apps[0].author.as_deref(), Some("Ada"));
        assert_eq!(apps[1].author, None);
        assert_eq!(apps[1].github, None);
        assert_eq!(
            apps[1].project_url.as_deref(),
            Some("https://example.com/dl")
        );
        assert_eq!(apps[2].github, None);
        assert_eq!(apps[3].github, None);
    }

    #[test]
    fn each_download_gets_its_own_partial_file() {
        let dest = Path::new("/cache/icons/abc.png");
        let first = partial_path(dest);
        let second = partial_path(dest);
        assert_ne!(first, second);
        assert_eq!(first.parent(), dest.parent());
        assert!(first
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".abc.png.part-"));
    }

    #[test]
    fn html_descriptions_become_plain_text() {
        assert_eq!(
            plain_text(
                "<p>Krita is a &quot;studio&quot;.</p>\n<p>It&apos;s <b>fast</b> &amp; free.</p>"
            ),
            "Krita is a \"studio\". It's fast & free."
        );
        assert_eq!(plain_text("<ul><li>One</li><li>Two</li></ul>"), "One Two");
        assert_eq!(
            plain_text("1 &lt; 2 &gt; 0 &#39;x&#39; &unknown; a<b"),
            "1 < 2 > 0 'x' &unknown; a<b"
        );
        assert_eq!(plain_text("  plain   text \n"), "plain text");
        // A multi-byte character near an ampersand must not split a slice.
        assert_eq!(plain_text("R&D — ünïcödé ✓"), "R&D — ünïcödé ✓");
        assert_eq!(plain_text("&—————"), "&—————");
        let apps =
            parse_feed(br#"{"items":[{"name":"A","description":"<p>Hi &amp; bye</p>"}]}"#).unwrap();
        assert_eq!(apps[0].description, "Hi & bye");
    }

    #[test]
    fn unterminated_tags_stay_literal_text() {
        assert_eq!(plain_text("a <b c &amp; <i d"), "a <b c & <i d");
        assert_eq!(plain_text("<p>x</p> <b y"), "x <b y");
        // Many openings without a `>`: linear, not one scan per opening.
        let long = "<a ".repeat(200_000);
        let start = std::time::Instant::now();
        assert_eq!(plain_text(&long), long.trim_end());
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn feed_strings_lose_interior_nuls() {
        let apps = parse_feed(
            br#"{"items":[
                {"name":"Ap\u0000p","description":"<p>D\u0000esc &#0;</p>",
                 "categories":["Util\u0000ity","\u0000"],
                 "links":[{"type":"Download","url":"https://e\u0000xample.com/dl"}]},
                {"name":"\u0000"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "App");
        assert_eq!(apps[0].description, "Desc &#0;");
        assert_eq!(apps[0].categories, ["Utility"]);
        assert_eq!(
            apps[0].project_url.as_deref(),
            Some("https://example.com/dl")
        );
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
    fn sections_group_by_main_category_with_an_other_bucket() {
        let apps = vec![
            app("zed", "", &["Development"]),
            app("Atom", "", &["Utility", "Development"]),
            app("Krita", "", &["Graphics"]),
            app("Odd", "", &["Qt"]),
            app("Bare", "", &[]),
        ];
        let names = |name| -> Vec<&str> {
            in_section(&apps, name)
                .iter()
                .map(|a| a.name.as_str())
                .collect()
        };
        assert_eq!(names("Developer Tools"), ["Atom", "zed"]);
        assert_eq!(names("Graphics & Photography"), ["Krita"]);
        assert_eq!(names(OTHER_SECTION), ["Bare", "Odd"]);
        assert!(names("Games").is_empty());
    }

    #[test]
    fn spotlight_is_stable_within_a_day_and_skips_bare_apps() {
        let mut apps: Vec<_> = (0..40)
            .map(|i| {
                let mut a = app(&format!("app{i}"), "does things", &[]);
                a.icon = Some(format!("app{i}/icons/a.png"));
                a.github = Some(("me".into(), format!("app{i}")));
                a
            })
            .collect();
        apps.push(app("NoRepo", "does things", &[]));
        let mut no_text = apps[0].clone();
        no_text.name = "NoText".into();
        no_text.description = " ".into();
        apps.push(no_text);

        let monday = spotlight(&apps, 20_000, 9);
        assert_eq!(monday.len(), 9);
        assert_eq!(monday, spotlight(&apps, 20_000, 9));
        assert_ne!(monday, spotlight(&apps, 20_001, 9));
        assert!(spotlight(&apps, 20_000, 100)
            .iter()
            .all(|a| a.name != "NoRepo" && a.name != "NoText"));
        assert_eq!(spotlight(&apps, 20_000, 100).len(), 40);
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

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "caerus-appimage-hub-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const ONE_APP_FEED: &[u8] = br#"{"items":[{"name":"App"}]}"#;

    #[test]
    fn cache_dated_in_the_future_is_stale() {
        let dir = temp_dir("future");
        std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
        let week_ago = std::time::SystemTime::now() - Duration::from_secs(7 * 86_400);
        assert!(matches!(load_cached_in(&dir, week_ago), Cached::Stale(_)));
        let moment_ago = std::time::SystemTime::now() - Duration::from_secs(5);
        assert!(matches!(
            load_cached_in(&dir, moment_ago),
            Cached::Fresh(..)
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_younger_than_a_day_is_fresh() {
        let dir = temp_dir("fresh");
        std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
        let now = std::time::SystemTime::now() + Duration::from_secs(3600);
        match load_cached_in(&dir, now) {
            Cached::Fresh(apps, left) => {
                assert_eq!(apps[0].name, "App");
                assert!(left <= FEED_MAX_AGE - Duration::from_secs(3600));
                assert!(left > FEED_MAX_AGE - Duration::from_secs(3700));
            }
            other => panic!("expected Fresh, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_older_than_a_day_is_stale_but_still_used() {
        let dir = temp_dir("stale");
        std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
        let now = std::time::SystemTime::now() + FEED_MAX_AGE + Duration::from_secs(60);
        match load_cached_in(&dir, now) {
            Cached::Stale(apps) => assert_eq!(apps[0].name, "App"),
            other => panic!("expected Stale, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_corrupt_cache_is_missing() {
        let dir = temp_dir("missing");
        let now = std::time::SystemTime::now();
        assert!(matches!(load_cached_in(&dir, now), Cached::Missing));
        std::fs::write(dir.join(FEED_FILE), b"{broken").unwrap();
        assert!(matches!(load_cached_in(&dir, now), Cached::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icon_cache_names_are_hashes_with_safe_extensions() {
        let png = icon_file_name("App/icons/a.png");
        assert!(png.ends_with(".png"));
        assert_eq!(png.len(), 64 + 4);
        assert!(png[..64]
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(icon_file_name("App/a.exe").len(), 64);
        assert!(icon_file_name("App/a.SVG").ends_with(".svg"));
        assert_ne!(icon_file_name("A/a.png"), icon_file_name("B/a.png"));
    }

    /// The download-and-cache path against a local feed: a fake `curl`
    /// first on `PATH` writes a fixture to its `-o` file.
    #[test]
    #[ignore = "mutates PATH and XDG_CACHE_HOME; run with --ignored --test-threads=1"]
    fn fetched_feed_is_parsed_and_cached() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("fixture");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let curl = bin.join("curl");
        std::fs::write(
            &curl,
            r#"#!/bin/sh
while [ $# -gt 0 ]; do
    if [ "$1" = -o ]; then out=$2; fi
    shift
done
printf '%s' '{"items":[{"name":"One","links":[{"type":"GitHub","url":"me/one"}]},{"name":"Two"}]}' >"$out"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
        let saved_path = std::env::var_os("PATH");
        let saved_cache = std::env::var_os("XDG_CACHE_HOME");
        let paths =
            std::iter::once(bin.clone()).chain(saved_path.iter().flat_map(std::env::split_paths));
        std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
        std::env::set_var("XDG_CACHE_HOME", &dir);
        let apps = fetch_feed();
        let cached = load_cached();
        match saved_path {
            Some(value) => std::env::set_var("PATH", value),
            None => std::env::remove_var("PATH"),
        }
        match saved_cache {
            Some(value) => std::env::set_var("XDG_CACHE_HOME", value),
            None => std::env::remove_var("XDG_CACHE_HOME"),
        }
        let apps = apps.unwrap();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].github, Some(("me".into(), "one".into())));
        assert!(matches!(cached, Cached::Fresh(ref saved, _) if *saved == apps));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The live catalogue. Needs the network, so the smoke run (every
    /// ignored test) skips it unless `CAERUS_NETWORK_TESTS` is set.
    #[test]
    #[ignore = "downloads the real catalogue when CAERUS_NETWORK_TESTS is set; mutates XDG_CACHE_HOME"]
    fn real_feed_loads() {
        if std::env::var_os("CAERUS_NETWORK_TESTS").is_none() {
            return;
        }
        let dir = temp_dir("real");
        let saved = std::env::var_os("XDG_CACHE_HOME");
        std::env::set_var("XDG_CACHE_HOME", &dir);
        let apps = fetch_feed();
        match saved {
            Some(value) => std::env::set_var("XDG_CACHE_HOME", value),
            None => std::env::remove_var("XDG_CACHE_HOME"),
        }
        let apps = apps.unwrap();
        assert!(apps.len() > 1000, "{}", apps.len());
        assert!(dir.join("caerus").join(FEED_FILE).is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn asset(name: &str) -> ReleaseAsset {
        ReleaseAsset {
            name: name.into(),
            release: crate::backend::appimage_update::Release {
                tag: "v1".into(),
                download_url: format!("https://example.com/{name}"),
                revision: String::new(),
                sha256: None,
                size: None,
            },
        }
    }

    fn names<'a>(assets: &[&'a ReleaseAsset]) -> Vec<&'a str> {
        assets.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn candidates_keep_this_arch_and_unmarked_appimages() {
        let assets: Vec<_> = [
            "A-x86_64.AppImage",
            "A-amd64.appimage",
            "A-aarch64.AppImage",
            "A.AppImage",
            "A.AppImage.zsync",
            "A-x86_64.tar.gz",
        ]
        .map(asset)
        .into();
        assert_eq!(
            names(&candidate_assets(&assets, "x86_64")),
            ["A-x86_64.AppImage", "A-amd64.appimage", "A.AppImage"]
        );
        assert_eq!(
            names(&candidate_assets(&assets, "aarch64")),
            ["A-aarch64.AppImage", "A.AppImage"]
        );
        // `x64` is a word of its own, not a part of `x86_64`.
        let x64: Vec<_> = ["A-x64.AppImage", "A-ARM64.AppImage"].map(asset).into();
        assert_eq!(names(&candidate_assets(&x64, "x86_64")), ["A-x64.AppImage"]);
        assert_eq!(
            names(&candidate_assets(&x64, "aarch64")),
            ["A-ARM64.AppImage"]
        );
    }

    #[test]
    fn only_other_arch_assets_leave_no_candidates() {
        let assets = vec![asset("A-aarch64.AppImage")];
        assert!(candidate_assets(&assets, "x86_64").is_empty());
    }

    #[test]
    fn fallback_pattern_replaces_the_tag_version() {
        use crate::backend::appimage_update_source::glob_matches;
        assert_eq!(
            fallback_pattern("App-1.2.3-x86_64.AppImage", "v1.2.3"),
            "App-*-x86_64.AppImage"
        );
        let twice = fallback_pattern("App-1.2.3-1.2.3.AppImage", "1.2.3");
        assert_eq!(twice, "App-*-*.AppImage");
        assert!(glob_matches(&twice, "App-1.2.3-1.2.3.AppImage"));
        assert_eq!(
            fallback_pattern("App.AppImage", "continuous"),
            "App.AppImage"
        );
        assert_eq!(fallback_pattern("App-1.AppImage", ""), "App-1.AppImage");
        // A short version only replaces whole words, never digits inside one.
        assert_eq!(
            fallback_pattern("App-6-x86_64.AppImage", "v6"),
            "App-*-x86_64.AppImage"
        );
    }

    #[test]
    fn fallback_pattern_replaces_a_v_prefixed_version() {
        assert_eq!(
            fallback_pattern("App-v1.2.3-x86_64.AppImage", "v1.2.3"),
            "App-v*-x86_64.AppImage"
        );
        assert_eq!(fallback_pattern("v1.2.3.AppImage", "1.2.3"), "v*.AppImage");
        // A `v` that ends a longer word is not a version prefix.
        assert_eq!(
            fallback_pattern("Appv1.2.3.AppImage", "1.2.3"),
            "Appv1.2.3.AppImage"
        );
    }

    #[test]
    fn fallback_source_keeps_a_pattern_only_when_it_picks_this_asset() {
        // A sibling for the same machine that the pattern also matches: the
        // update check tells them apart by shape, so the pattern stays.
        let source = fallback_source(
            "me",
            "app",
            "App-1.2.3.AppImage",
            "v1.2.3",
            &["App-1.2.3.AppImage", "App-1.2.3-debug.AppImage"],
            "x86_64",
        );
        assert_eq!(source, "github:me/app@latest:App-*.AppImage");
        // A tag whose version is not in the asset name leaves the exact name.
        let source = fallback_source(
            "me",
            "app",
            "App-20240105.AppImage",
            "release-2024-01",
            &["App-20240105.AppImage"],
            "x86_64",
        );
        assert_eq!(source, "github:me/app@latest:App-20240105.AppImage");
        let source = fallback_source(
            "me",
            "app",
            "App-1.2.3-x86_64.AppImage",
            "v1.2.3",
            &["App-1.2.3-x86_64.AppImage", "App-1.2.3-aarch64.AppImage"],
            "x86_64",
        );
        assert_eq!(source, "github:me/app@latest:App-*-x86_64.AppImage");
    }

    #[test]
    fn other_arch_siblings_do_not_make_an_unmarked_pattern_ambiguous() {
        // electron-builder: x64 has no arch word, arm64 does. Update checks
        // drop the arm64 asset on x86_64, so the wildcard stays usable.
        let assets = [
            "App-1.2.3.AppImage",
            "App-1.2.3-arm64.AppImage",
            "App-1.2.3.tar.gz",
        ];
        let source = fallback_source(
            "me",
            "app",
            "App-1.2.3.AppImage",
            "v1.2.3",
            &assets,
            "x86_64",
        );
        assert_eq!(source, "github:me/app@latest:App-*.AppImage");
        // On arm64 the unmarked asset is not dropped: keep the exact name.
        let source = fallback_source(
            "me",
            "app",
            "App-1.2.3-arm64.AppImage",
            "v1.2.3",
            &assets,
            "aarch64",
        );
        assert_eq!(source, "github:me/app@latest:App-*-arm64.AppImage");
    }

    #[test]
    fn fallback_source_is_a_github_source() {
        use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
        assert_eq!(
            parse_update_source(&fallback_source(
                "me",
                "app",
                "App-1.0.AppImage",
                "1.0",
                &["App-1.0.AppImage"],
                "x86_64",
            )),
            UpdateSource::GitHub {
                owner: "me".into(),
                repo: "app".into(),
                tag: "latest".into(),
                asset_glob: "App-*.AppImage".into(),
            }
        );
    }

    #[test]
    fn installed_matches_repo_case_insensitively() {
        let integrated = vec![AppImageApp {
            update_source: "github:Me/App@latest:x".into(),
            ..Default::default()
        }];
        let hub = HubApp {
            github: Some(("me".into(), "app".into())),
            ..app("App", "", &[])
        };
        assert!(installed_app(&hub, &["App"], &integrated).is_some());
        assert!(installed_app(&app("App", "", &[]), &["App"], &integrated).is_none());
        let other = HubApp {
            github: Some(("me".into(), "other".into())),
            ..app("Other", "", &[])
        };
        assert!(installed_app(&other, &["Other"], &integrated).is_none());
    }

    #[test]
    fn products_sharing_a_repository_keep_their_own_files() {
        let products = ["Converter432Hz", "Player432Hz-3.0", "YangDownloader"];
        let file = "Converter432Hz-3.1-x64.AppImage";
        assert!(belongs_to(file, "Converter432Hz", &products));
        assert!(!belongs_to(file, "Player432Hz-3.0", &products));
        // The longest name wins: Firefox ESR's file is not Firefox's.
        let firefox = ["Firefox", "Firefox_ESR"];
        assert!(belongs_to(
            "firefox-esr-115.AppImage",
            "Firefox_ESR",
            &firefox
        ));
        assert!(!belongs_to("firefox-esr-115.AppImage", "Firefox", &firefox));
        assert!(belongs_to("firefox-120.AppImage", "Firefox", &firefox));
        // Naming no product, or one product per repository: everyone's.
        assert!(belongs_to("app-x86_64.AppImage", "Firefox", &firefox));
        assert!(belongs_to("Other-1.AppImage", "App", &["App"]));
        // The same product listed twice under different spellings.
        assert!(belongs_to("cric-1.AppImage", "CRIC", &["CRIC", "cric"]));

        let assets: Vec<ReleaseAsset> = [
            "Converter432Hz-3.1-x64.AppImage",
            "Player432Hz-3.1-x64.AppImage",
        ]
        .into_iter()
        .map(asset)
        .collect();
        let all: Vec<&ReleaseAsset> = assets.iter().collect();
        assert_eq!(
            names(&product_assets(&all, "Player432Hz-3.0", &products)),
            ["Player432Hz-3.1-x64.AppImage"]
        );
        // The hub's versioned entry names its files without the version.
        assert!(belongs_to(
            "Player432Hz-3.1-x64.AppImage",
            "Player432Hz-3.0",
            &products
        ));
        assert!(!belongs_to(
            "Player432Hz-*-x64.AppImage",
            "Converter432Hz",
            &products
        ));
        assert_eq!(name_word("python3"), "python3");
        assert_eq!(name_word("Player432Hz-3.0"), "player432hz");
        assert_eq!(name_word("-3.0"), "30");
        // A product none of whose files carry its name sees them all.
        assert_eq!(product_assets(&all, "YangDownloader", &products).len(), 2);

        let integrated = vec![AppImageApp {
            update_source: "github:me/apps@latest:Converter432Hz-*-x64.AppImage".into(),
            ..Default::default()
        }];
        let hub = |name: &str| HubApp {
            github: Some(("me".into(), "apps".into())),
            ..app(name, "", &[])
        };
        assert!(installed_app(&hub("Converter432Hz"), &products, &integrated).is_some());
        assert!(installed_app(&hub("Player432Hz-3.0"), &products, &integrated).is_none());
    }

    #[test]
    #[ignore = "mutates HOME/XDG_DATA_HOME/XDG_CACHE_HOME; run with --ignored --test-threads=1"]
    fn prepare_install_downloads_then_asks_before_running_the_appimage() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("install");
        let saved: Vec<_> = ["HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"]
            .into_iter()
            .map(|key| (key, std::env::var_os(key)))
            .collect();
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
        std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));
        // Runs only through its extraction runtime, so it needs consent.
        let fixture = root.join("served/App-1.0-x86_64.AppImage");
        std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
        std::fs::write(
            &fixture,
            "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    printf '[Desktop Entry]\\nType=Application\\nName=Hub App\\nExec=AppRun\\n' > squashfs-root/app.desktop\n    ;;\n  *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut served = asset("App-1.0-x86_64.AppImage");
        served.release.tag = "v1.0".into();
        served.release.revision = "9@t".into();
        served.release.download_url = format!("file://{}", fixture.display());
        let hub = HubApp {
            github: Some(("me".into(), "app".into())),
            ..app("Hub App", "", &[])
        };

        let stages = std::cell::RefCell::new(Vec::new());
        let names = [served.name.as_str()];
        let prepared = prepare_install(&hub, &served, &names, &|p| stages.borrow_mut().push(p));
        let result = match prepared {
            Ok(PreparedInstall::NeedsRuntimeConsent(staged)) => {
                assert!(staged.detail().contains("Hub App"));
                assert!(staged.detail().contains("no published SHA-256 digest"));
                staged.install_with_runtime_consent()
            }
            Ok(PreparedInstall::Installed(_)) => Err("installed without consent".into()),
            Err(e) => Err(e),
        };
        for (key, value) in saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        let installed = result.unwrap();
        assert_eq!(installed.name, "Hub App");
        assert_eq!(
            installed.update_source,
            "github:me/app@latest:App-*-x86_64.AppImage"
        );
        assert_eq!(installed.version, "v1.0");
        assert_eq!(installed.revision, "9@t");
        // Named after the release asset, not after the scratch download.
        assert!(installed
            .appimage_path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("app-1-0-x86-64"));
        assert!(stages
            .borrow()
            .contains(&crate::backend::appimage_update::UpdateProgress::AwaitingRuntimeConsent));
        let _ = std::fs::remove_dir_all(&root);
    }
}
