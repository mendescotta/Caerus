// SPDX-License-Identifier: GPL-3.0-or-later
//! The catalogue and its icons: parsing, download and cache.
use super::HubApp;
use crate::backend::appimage_update::valid_github_name;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

const ICON_BASE: &str = "https://appimage.github.io/database/";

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

pub(super) fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    clean(value.get(key)?.as_str()?)
}

/// `"owner/repo"`, both valid GitHub names.
fn github_repo(url: &str) -> Option<(String, String)> {
    let (owner, repo) = url.trim().split_once('/')?;
    (valid_github_name(owner) && valid_github_name(repo))
        .then(|| (owner.to_owned(), repo.to_owned()))
}

/// `None` also for an app without a GitHub repository: it cannot be installed.
fn parse_app(item: &serde_json::Value) -> Option<HubApp> {
    let name = text(item, "name")?;
    let links: &[serde_json::Value] = item
        .get("links")
        .and_then(|v| v.as_array())
        .map_or(&[], Vec::as_slice);
    let github = links
        .iter()
        .filter(|l| l.get("type").and_then(|t| t.as_str()) == Some("GitHub"))
        .find_map(|l| text(l, "url"))?;
    let github = github_repo(&github)?;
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
        name,
    })
}

/// The feed's descriptions are HTML snippets (`<p>`, `<ul><li>`): their text
/// only, with tags dropped, common entities decoded and whitespace
/// collapsed. Nothing is ever interpreted as markup.
pub(super) fn plain_text(html: &str) -> String {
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

/// Where the hub serves `icon`, a feed icon path, when that is safe to fetch.
pub(super) fn icon_url(icon: &str) -> Option<String> {
    safe_icon_path(icon).then(|| format!("{ICON_BASE}{}", encode_path(icon)))
}

/// The feed's location.
pub const FEED_URL: &str = "https://appimage.github.io/feed.json";

/// A cached feed younger than this is used without fetching it again.
pub const FEED_MAX_AGE: Duration = Duration::from_secs(24 * 3600);

pub(super) const FEED_FILE: &str = "appimagehub-feed.json";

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

pub(super) fn load_cached_in(dir: &Path, now: SystemTime) -> Cached {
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
pub(super) fn curl() -> Command {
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
pub(super) fn partial_path(dest: &Path) -> PathBuf {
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
    // A left-over file only takes space.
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
pub(super) fn icon_file_name(path: &str) -> String {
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

/// The file of `icon`, a feed icon path, downloaded into the cache first when
/// missing.
pub fn cached_icon(icon: &str) -> Result<PathBuf, String> {
    let url = icon_url(icon).ok_or("this app has no usable icon")?;
    let dir = cache_dir()
        .ok_or("there is no cache directory")?
        .join(ICON_DIR);
    let path = dir.join(icon_file_name(icon));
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
