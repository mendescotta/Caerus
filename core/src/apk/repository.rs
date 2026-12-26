// SPDX-License-Identifier: GPL-3.0-or-later
//! The lines of the repository list that Caerus owns; see apk-repositories(5).
use crate::Invalid;
use alloc::format;
use alloc::string::String;

const MAX_URL_BYTES: usize = 1024;
const UNKNOWN_KIND: Invalid =
    Invalid("repository must be an http(s) or file URL or an absolute path");

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Format {
    V2,
    V3,
}

/// A repository in the form apk reads from a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Repository<'a> {
    format: Format,
    url: &'a str,
}

impl Format {
    pub fn word(self) -> &'static str {
        match self {
            Self::V2 => "v2",
            Self::V3 => "v3",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        [Self::V2, Self::V3]
            .into_iter()
            .find(|format| format.word() == word)
    }
}

impl<'a> Repository<'a> {
    pub fn new(format: Format, url: &'a str) -> Result<Self, Invalid> {
        check_url(url)?;
        Ok(Self { format, url })
    }

    /// A URL without a word is version 2. Comments, tags and direct links to
    /// an index are no repositories of ours.
    pub fn parse(line: &'a str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let first = words.next()?;
        let (format, url) = match Format::parse(first) {
            Some(format) => (format, words.next()?),
            None if first.ends_with(".adb") || first.ends_with(".tar.gz") => return None,
            None => (Format::V2, first),
        };
        let repository = Self::new(format, url).ok()?;
        words.next().is_none().then_some(repository)
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn url(&self) -> &'a str {
        self.url
    }

    /// Always names the format: apk takes a bare URL that ends in `.adb` or
    /// `.tar.gz` for an index.
    pub fn line(&self) -> String {
        format!("{} {}", self.format.word(), self.url)
    }
}

/// Stricter than apk, which stops reading a list at a line it does not like
/// and so would lose the repositories below it.
pub fn check_url(url: &str) -> Result<(), Invalid> {
    if url.len() > MAX_URL_BYTES {
        return Err(Invalid("repository URL is longer than 1024 characters"));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(Invalid(
            "repository URL must not contain spaces or control characters",
        ));
    }
    if url.contains('$') {
        return Err(Invalid(
            "repository URL must not contain '$' (apk expands variables)",
        ));
    }
    match url.split_once("://") {
        Some((scheme, rest)) => check_location(scheme, rest),
        None if is_absolute(url) => check_path(url),
        None => Err(UNKNOWN_KIND),
    }
}

/// Whether what apk calls a repository is the one at `url`.
pub fn is_same(shown: &str, url: &str) -> bool {
    shown.trim_end_matches('/') == url.trim_end_matches('/')
}

fn check_location(scheme: &str, rest: &str) -> Result<(), Invalid> {
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if authority.contains('@') {
        return Err(Invalid(
            "repository URLs with credentials are not accepted (the list is readable \
             by every user and the URL is kept in history)",
        ));
    }
    match scheme {
        "http" | "https" if !is_authority(authority) => Err(Invalid(
            "repository URL needs a valid host name and optional port",
        )),
        "file" if !authority.is_empty() || !is_absolute(path) => {
            Err(Invalid("file URLs must look like file:///absolute/path"))
        }
        "http" | "https" | "file" => check_path(path),
        _ => Err(UNKNOWN_KIND),
    }
}

/// Anything but the root itself.
fn is_absolute(path: &str) -> bool {
    path.starts_with('/') && !path.trim_end_matches('/').is_empty()
}

fn check_path(path: &str) -> Result<(), Invalid> {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~/%+:,=".contains(&b);
    let is_accepted = path.bytes().all(is_plain) && path.split('/').all(|part| part != "..");
    is_accepted.then_some(()).ok_or(Invalid(
        "repository path contains characters that are not accepted",
    ))
}

fn is_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        // The colons of an IPv6 address are not the one before the port.
        return rest.split_once(']').is_some_and(|(address, rest)| {
            is_ipv6(address) && (rest.is_empty() || rest.strip_prefix(':').is_some_and(is_port))
        });
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => is_host(host) && is_port(port),
        None => is_host(authority),
    }
}

fn is_ipv6(address: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_hexdigit() || b":.".contains(&b);
    address.len() >= 2 && address.contains(':') && address.bytes().all(is_plain)
}

fn is_host(host: &str) -> bool {
    host.split('.').all(|label| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    })
}

fn is_port(port: &str) -> bool {
    port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|number| number != 0)
}
