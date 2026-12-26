// SPDX-License-Identifier: GPL-3.0-or-later
//! Flatpak commands, which run as the user or in the helper:
//!
//! - `FLATPAK_INSTALL <remote> <ref>`
//! - `FLATPAK_UPDATE <ref>` and `FLATPAK_REMOVE <ref>`
//! - `FLATPAK_REMOTE_ADD <name> <url>`
//! - `FLATPAK_REMOTE_REMOVE <name>`
use crate::Invalid;
use alloc::vec;
use alloc::vec::Vec;

const MAX_REF_BYTES: usize = 255;

#[derive(Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Install { remote: &'a str, app: &'a str },
    Update { app: &'a str },
    Remove { app: &'a str },
    AddRemote { name: &'a str, url: &'a str },
    RemoveRemote { name: &'a str },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Scope {
    #[default]
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    /// Only results.
    Plain,
    Progress,
}

impl Scope {
    pub fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }

    /// As settings store it.
    pub fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn parse(key: &str) -> Option<Self> {
        [Self::User, Self::System]
            .into_iter()
            .find(|scope| scope.key() == key.trim())
    }
}

impl<'a> Command<'a> {
    /// `None` if this is no Flatpak command at all.
    pub fn parse(verb: &str, arguments: &'a str) -> Option<Result<Self, Invalid>> {
        Some(match verb {
            "FLATPAK_INSTALL" => Self::parse_install(arguments),
            "FLATPAK_UPDATE" => check_ref(arguments).map(|app| Self::Update { app }),
            "FLATPAK_REMOVE" => check_ref(arguments).map(|app| Self::Remove { app }),
            "FLATPAK_REMOTE_ADD" => Self::parse_add_remote(arguments),
            "FLATPAK_REMOTE_REMOVE" => {
                check_remote(arguments).map(|name| Self::RemoveRemote { name })
            }
            _ => return None,
        })
    }

    fn parse_install(arguments: &'a str) -> Result<Self, Invalid> {
        let (remote, app) = arguments
            .split_once(' ')
            .ok_or(Invalid("expected a remote and a ref"))?;
        Ok(Self::Install {
            remote: check_remote(remote)?,
            app: check_ref(app)?,
        })
    }

    fn parse_add_remote(arguments: &'a str) -> Result<Self, Invalid> {
        let (name, url) = arguments
            .split_once(' ')
            .ok_or(Invalid("expected a remote name and a URL"))?;
        let name = check_remote(name)?;
        if !is_repository_url(url) {
            return Err(Invalid("invalid repository URL"));
        }
        Ok(Self::AddRemote { name, url })
    }

    /// The arguments for `flatpak`. Give it no input: a question that `-y`
    /// does not answer then fails instead of waiting.
    pub fn arguments(&self, scope: Scope, output: Output) -> Vec<&'a str> {
        let scope = scope.flag();
        // "--noninteractive" would silence the progress.
        let quiet = match output {
            Output::Plain => ["--noninteractive", "-y"],
            Output::Progress => ["-y", "-v"],
        };
        let change = |verb, names: &[&'a str]| {
            let options = [verb, scope, quiet[0], quiet[1], "--"];
            [&options, names].concat()
        };
        match *self {
            Self::Install { remote, app } => change("install", &[remote, app]),
            Self::Update { app } => change("update", &[app]),
            Self::Remove { app } => change("uninstall", &[app]),
            Self::AddRemote { name, url } => {
                vec!["remote-add", scope, "--if-not-exists", "--", name, url]
            }
            Self::RemoveRemote { name } => vec!["remote-delete", scope, "--", name],
        }
    }
}

/// An application, also with architecture and branch as in `org.example.App//stable`.
/// Flatpak takes bundles, URLs and images in the same place, even after `--`;
/// those are not accepted.
pub fn is_ref(text: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"._-/".contains(&b);
    text.len() <= MAX_REF_BYTES
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text.bytes().all(is_plain)
        && !text.ends_with(".flatpak")
        && !text.ends_with(".flatpakref")
}

pub fn is_remote(name: &str) -> bool {
    is_ref(name) && !name.contains('/')
}

/// An address that XBPS and Flatpak can fetch from.
pub fn is_repository_url(url: &str) -> bool {
    let schemes = ["https://", "http://", "ftp://", "file://", "/"];
    !url.contains(|c: char| c.is_control() || c.is_whitespace())
        && schemes.iter().any(|scheme| url.starts_with(scheme))
}

fn check_ref(text: &str) -> Result<&str, Invalid> {
    is_ref(text)
        .then_some(text)
        .ok_or(Invalid("invalid flatpak ref"))
}

fn check_remote(name: &str) -> Result<&str, Invalid> {
    is_remote(name)
        .then_some(name)
        .ok_or(Invalid("invalid flatpak remote name"))
}
