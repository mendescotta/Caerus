// SPDX-License-Identifier: GPL-3.0-or-later
//! New versions of configuration files that the package manager did not install
//! because the user had changed the old one: `<name>.new-<version>` from XBPS,
//! `<name>.apk-new` from APK.
use crate::Invalid;
use crate::backend::Backend;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// As in Linux.
const MAX_PATH_BYTES: usize = 4096;
const FOLDER: &str = "/etc/";
const NO_FILE: &str = "-";

/// A pending file's name, taken apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name<'a> {
    /// The file it would replace.
    pub base: &'a str,
    /// Known for XBPS only.
    pub version: Option<&'a str>,
}

/// A file as it was when the user looked at it. The helper touches it only if
/// it is still the same. The time of the last status change shows edits that
/// restore the modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub modified_ns: i128,
    pub changed_ns: i128,
}

/// What to do with a pending file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Install it over the base, which was in this state or missing.
    Accept {
        base: Option<Identity>,
    },
    Discard,
}

/// `CONFNEW_ACCEPT <path> <pending> <base>` or `CONFNEW_DISCARD <path> <pending>`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Command<'a> {
    pub path: &'a str,
    pub pending: Identity,
    pub decision: Decision,
}

impl<'a> Name<'a> {
    pub fn parse(file_name: &'a str, backend: Backend) -> Option<Self> {
        let (base, version) = match backend {
            Backend::Apk => (file_name.strip_suffix(".apk-new")?, None),
            Backend::Xbps => {
                let (base, version) = file_name.rsplit_once(".new-")?;
                (
                    base,
                    Some(version)
                        .filter(|text| is_xbps_version(text))
                        .map(Some)?,
                )
            }
        };
        (!base.is_empty()).then_some(Self { base, version })
    }
}

impl Identity {
    pub fn parse(text: &str) -> Option<Self> {
        let fields: Vec<_> = text.split(':').collect();
        let [device, inode, size, modified, changed] = fields[..] else {
            return None;
        };
        let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
        let size_of = |text: &str| is_number(text).then(|| text.parse().ok())?;
        let time = |text: &str| {
            let digits = text.strip_prefix('-').unwrap_or(text);
            is_number(digits).then(|| text.parse().ok())?
        };
        Some(Self {
            device: size_of(device)?,
            inode: size_of(inode)?,
            size: size_of(size)?,
            modified_ns: time(modified)?,
            changed_ns: time(changed)?,
        })
    }

    /// Whether only the status may have changed, as linking and renaming do.
    pub fn is_same_content(&self, other: &Self) -> bool {
        let changed_ns = other.changed_ns;
        Self {
            changed_ns,
            ..*self
        } == *other
    }

    fn encode(&self) -> String {
        let Self {
            device,
            inode,
            size,
            modified_ns,
            changed_ns,
        } = self;
        format!("{device}:{inode}:{size}:{modified_ns}:{changed_ns}")
    }
}

impl<'a> Command<'a> {
    /// `None` if this is no such command at all.
    pub fn parse(verb: &str, arguments: &'a str) -> Option<Result<Self, Invalid>> {
        let fields: Vec<_> = arguments.split(' ').collect();
        Some(match verb {
            "CONFNEW_ACCEPT" => Self::parse_accept(&fields).ok_or(Invalid(
                "expected: CONFNEW_ACCEPT <path> <pending-id> <base-id|->",
            )),
            "CONFNEW_DISCARD" => Self::parse_discard(&fields)
                .ok_or(Invalid("expected: CONFNEW_DISCARD <path> <pending-id>")),
            _ => return None,
        })
    }

    fn parse_accept(fields: &[&'a str]) -> Option<Self> {
        let [path, pending, base] = fields else {
            return None;
        };
        let base = match *base {
            NO_FILE => None,
            base => Some(Identity::parse(base)?),
        };
        Some(Self {
            path,
            pending: Identity::parse(pending)?,
            decision: Decision::Accept { base },
        })
    }

    fn parse_discard(fields: &[&'a str]) -> Option<Self> {
        let [path, pending] = fields else {
            return None;
        };
        Some(Self {
            path,
            pending: Identity::parse(pending)?,
            decision: Decision::Discard,
        })
    }

    pub fn line(&self) -> String {
        let (path, pending) = (self.path, self.pending.encode());
        match self.decision {
            Decision::Accept { base } => {
                let base = base.map_or(NO_FILE.to_string(), |base| base.encode());
                format!("CONFNEW_ACCEPT {path} {pending} {base}")
            }
            Decision::Discard => format!("CONFNEW_DISCARD {path} {pending}"),
        }
    }
}

/// Checks the full path of a pending file and returns that of its base.
pub fn base_path(path: &str, backend: Backend) -> Result<String, Invalid> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err(Invalid("path is empty or too long"));
    }
    if path.contains(|c: char| c.is_control() || c.is_whitespace()) {
        return Err(Invalid("path contains control characters or whitespace"));
    }
    let Some(inside) = path.strip_prefix(FOLDER) else {
        return Err(Invalid("path must be under /etc/"));
    };
    if inside
        .split('/')
        .any(|part| ["", ".", ".."].contains(&part))
    {
        return Err(Invalid("path has an empty, '.' or '..' component"));
    }
    let (folder, file_name) = path.rsplit_once('/').unwrap_or(("", path));
    let name = Name::parse(file_name, backend)
        .ok_or(Invalid("file name is not a pending configuration file"))?;
    Ok(format!("{folder}/{}", name.base))
}

/// `<version>_<revision>`
pub fn is_xbps_version(text: &str) -> bool {
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"+.~".contains(&b);
    text.rsplit_once('_').is_some_and(|(version, revision)| {
        version.starts_with(|c: char| c.is_ascii_digit())
            && version.bytes().all(is_plain)
            && !revision.is_empty()
            && revision.bytes().all(|b| b.is_ascii_digit())
    })
}
