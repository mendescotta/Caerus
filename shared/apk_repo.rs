//! APK repository lines of the Caerus-owned list: `v2 <url>` (index
//! `<url>/<arch>/APKINDEX.tar.gz`) or `v3 <url>` (`Packages.adb`), as in
//! apk-repositories(5) and repoparser.c (v3.0.0). Bare `<url>` lines are read
//! as v2; new entries always carry the explicit `v2` because apk reads a bare
//! URL ending in `.adb` or `.tar.gz` as a direct index (type `ndx`).
//! Shared by the GUI (validation, listing) and the root helper (writing).

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RepoFormat {
    V2,
    V3,
}

impl RepoFormat {
    /// The protocol / list-line word (`v2`/`v3`).
    pub fn word(self) -> &'static str {
        match self {
            Self::V2 => "v2",
            Self::V3 => "v3",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "v2" => Some(Self::V2),
            "v3" => Some(Self::V3),
            _ => None,
        }
    }
}

const MAX_URL_LEN: usize = 1024;

fn safe_path(path: &str) -> bool {
    path.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~/%+:,=".contains(&b))
        && !path.split('/').any(|segment| segment == "..")
}

fn valid_host(host: &str) -> bool {
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner.contains(':')
            && inner.len() >= 2
            && inner
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    !host.is_empty()
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

fn valid_authority(authority: &str) -> bool {
    // An IPv6 literal contains colons itself: the port follows the `]`.
    let (host, port) = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => {
                let after = &authority[end + 1..];
                let port = if after.is_empty() {
                    None
                } else {
                    // Anything after `]` other than `:port` is junk.
                    match after.strip_prefix(':') {
                        Some(port) => Some(port),
                        None => return false,
                    }
                };
                (&authority[..=end], port)
            }
            None => return false,
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port_ok = port.is_none_or(|p| {
        !p.is_empty()
            && p.len() <= 5
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    port_ok && valid_host(host)
}

/// Checks a repository base URL (`http(s)://host[:port]/path`,
/// `file:///path`, or an absolute path). Strict on purpose: apk stops parsing
/// the whole list at an entry it rejects, which would hide later lines.
pub fn check_url(url: &str) -> Result<(), &'static str> {
    if url.len() > MAX_URL_LEN {
        return Err("repository URL is longer than 1024 characters");
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("repository URL must not contain spaces or control characters");
    }
    if url.contains('$') {
        return Err("repository URL must not contain '$' (apk expands variables)");
    }
    let bad_path = "repository path contains characters that are not accepted";
    if let Some((scheme, rest)) = url.split_once("://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.contains('@') {
            return Err(
                "repository URLs with credentials are not accepted (the list is readable \
                 by every user and the URL is kept in history)",
            );
        }
        let path = &rest[authority.len()..];
        return match scheme {
            "http" | "https" => {
                if !valid_authority(authority) {
                    Err("repository URL needs a valid host name and optional port")
                } else if !safe_path(path) {
                    Err(bad_path)
                } else {
                    Ok(())
                }
            }
            "file" => {
                if !authority.is_empty() || path.trim_end_matches('/').len() < 2 {
                    Err("file URLs must look like file:///absolute/path")
                } else if !safe_path(path) {
                    Err(bad_path)
                } else {
                    Ok(())
                }
            }
            _ => Err("repository must be an http(s) or file URL or an absolute path"),
        };
    }
    if url.starts_with('/') && url.trim_end_matches('/').len() >= 2 {
        return if safe_path(url) {
            Ok(())
        } else {
            Err(bad_path)
        };
    }
    Err("repository must be an http(s) or file URL or an absolute path")
}

pub fn valid_url(url: &str) -> bool {
    check_url(url).is_ok()
}

/// The line written to the list: always with the explicit format word.
pub fn line(format: RepoFormat, url: &str) -> String {
    format!("{} {url}", format.word())
}

/// Parses a list line (`<url>`, `v2 <url>` or `v3 <url>`); a bare URL and
/// `v2 <url>` are the same repository. Comments, blanks, tags, variables,
/// components and direct index URLs (`.adb`, `.tar.gz`) give `None`.
pub fn parse_line(line: &str) -> Option<(RepoFormat, String)> {
    let mut words = line.split_whitespace();
    let first = words.next()?;
    let (format, url) = match RepoFormat::parse(first) {
        Some(format) => (format, words.next()?),
        None if first.ends_with(".adb") || first.ends_with(".tar.gz") => return None,
        None => (RepoFormat::V2, first),
    };
    (words.next().is_none() && valid_url(url)).then(|| (format, url.to_string()))
}

/// Whether the repository identifier printed by `apk query --fields
/// repositories` is this base URL. In v3.0.0 (database.c
/// `add_repository_component`, query.c) `url_printable` of a v2/v3 repository
/// is its base URL (trailing slashes trimmed, no arch or index file name).
pub fn same_base(resolved: &str, url: &str) -> bool {
    resolved.trim_end_matches('/') == url.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_are_strict() {
        for ok in [
            "https://example.org/a",
            "http://h/x",
            "https://example.org",
            "https://example.org:8443/a/b-c_d.e",
            "https://[2001:db8::1]:443/x",
            "https://[::1]/repo",
            "https://[::1]:443/repo",
            "https://192.168.1.2/repo/",
            "file:///srv/repo",
            "/srv/repo",
        ] {
            assert!(valid_url(ok), "{ok}");
        }
        let too_long = format!("https://h/{}", "a".repeat(1100));
        for bad in [
            "",
            "https//example.org/repo",
            "https://",
            "https:///",
            "https:///path",
            "https://./x",
            "https://-a.example/x",
            "https://a..b/x",
            "https://h:0/x",
            "https://h:99999/x",
            "https://h:/x",
            "https://[::1/x",
            "https://[::1]junk/repo",
            "https://[::1]x:443/repo",
            "https://[::1]:/repo",
            "https://[zz]/x",
            "ftp://h/x",
            "file://host/x",
            "file:///",
            "/",
            "//",
            "example.org",
            "https://a b",
            "https://a\nb",
            "https://h/$arch",
            "https://h/a?x=1",
            "https://h/a#f",
            "https://h/a\\b",
            "https://h/../x",
            "https://h/a\"b",
            "set x=y",
            "v3 https://h",
            too_long.as_str(),
        ] {
            assert!(!valid_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn credentials_are_refused_with_a_clear_reason() {
        for url in [
            "https://user:pw@example.org/x",
            "https://user@example.org/x",
            "http://@example.org/x",
        ] {
            let err = check_url(url).unwrap_err();
            assert!(err.contains("credentials"), "{url}: {err}");
        }
    }

    #[test]
    fn lines_use_an_explicit_format_and_bare_urls_are_v2() {
        assert_eq!(line(RepoFormat::V2, "https://h/m"), "v2 https://h/m");
        assert_eq!(line(RepoFormat::V3, "https://h/m"), "v3 https://h/m");
        for format in [RepoFormat::V2, RepoFormat::V3] {
            let l = line(format, "https://h/m");
            assert_eq!(parse_line(&l), Some((format, "https://h/m".to_string())));
        }
        let v2 = Some((RepoFormat::V2, "https://h/m".to_string()));
        assert_eq!(parse_line("https://h/m"), v2);
        assert_eq!(parse_line("  v2   https://h/m "), v2);
        for bad in [
            "",
            "# c",
            "v3",
            "v3 a b",
            "v4 https://h/m",
            "@tag https://h/m",
            "https://h/m x",
            "v3 nonsense",
            "https://h/Packages.adb",
            "https://h/x.tar.gz",
        ] {
            assert_eq!(parse_line(bad), None, "{bad:?}");
        }
        // Explicit v2 can carry an index-like name.
        assert!(parse_line("v2 https://h/x.tar.gz").is_some());
    }

    #[test]
    fn base_identity_is_whole_url_after_trimming_slashes() {
        // `apk query --fields repositories` prints base URLs (database.c).
        assert!(same_base("https://h/main", "https://h/main"));
        assert!(same_base("https://h/main/", "https://h/main"));
        assert!(!same_base("https://h/main-debug", "https://h/main"));
        assert!(!same_base(
            "https://h/main/x86_64/APKINDEX.tar.gz",
            "https://h/main"
        ));
    }
}
