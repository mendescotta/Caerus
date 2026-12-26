// SPDX-License-Identifier: GPL-3.0-or-later
//! Files of a process under `/proc`.
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

const KERNEL_THREAD: u64 = 0x0020_0000;
/// Longest name that is passed on.
const MAX_NAME_CHARS: usize = 32;

/// `/proc/<pid>/stat`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stat {
    pub name: String,
    pub parent: u32,
    /// The process that leads the session, by its pid.
    pub session: u32,
    pub is_kernel_thread: bool,
    /// Tells a process from a later one with the same pid.
    pub start: u64,
}

/// A line of `/proc/<pid>/maps` that shows a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub path: String,
    /// "major:minor"
    pub device: String,
    pub inode: u64,
    pub is_deleted: bool,
}

impl Stat {
    /// The name is in parentheses and may contain some itself.
    pub fn parse(text: &str) -> Option<Self> {
        let (_, rest) = text.split_once('(')?;
        let (name, rest) = rest.rsplit_once(')')?;
        let fields: Vec<_> = rest.split_whitespace().collect();
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        Some(Self {
            name: name.to_owned(),
            parent: number(1)?.try_into().ok()?,
            session: number(3)?.try_into().ok()?,
            is_kernel_thread: number(6)? & KERNEL_THREAD != 0,
            start: number(19)?,
        })
    }
}

impl Mapping {
    /// `address permissions offset device inode path`, with spaces in the path.
    pub fn parse(line: &str) -> Option<Self> {
        let mut rest = line;
        let mut fields = [""; 5];
        for field in &mut fields {
            (*field, rest) = rest.trim_start().split_once(char::is_whitespace)?;
        }
        let [_, _, _, device, inode] = fields;
        let inode = inode.parse().ok().filter(|&inode| inode != 0)?;
        let path = rest.trim();
        let deleted = path.strip_suffix(" (deleted)");
        let is_file =
            path.starts_with('/') && !path.starts_with("/memfd:") && !path.starts_with("/dev/");
        is_file.then(|| Self {
            path: deleted.unwrap_or(path).to_owned(),
            device: device.to_owned(),
            inode,
            is_deleted: deleted.is_some(),
        })
    }

    /// `libx.so` or `libx.so.1`
    pub fn is_library(&self) -> bool {
        self.path.ends_with(".so") || self.path.contains(".so.")
    }

    /// Whether this is on the device that stat(2) calls `number`. Filesystems
    /// such as btrfs show another one here, with major 0; those pass.
    pub fn is_on_device(&self, number: u64) -> bool {
        let hex = |text| u64::from_str_radix(text, 16).ok();
        let numbers = || {
            let (major, minor) = self.device.split_once(':')?;
            Some((hex(major)?, hex(minor)?))
        };
        // As gnu_dev_major and gnu_dev_minor take it apart.
        let major = ((number >> 8) & 0xfff) | ((number >> 32) & !0xfff);
        let minor = (number & 0xff) | ((number >> 12) & !0xff);
        numbers().is_some_and(|shown| shown.0 == 0 || shown == (major, minor))
    }
}

/// The real and the effective user in `/proc/<pid>/status`.
pub fn parse_users(status: &str) -> Option<(u32, u32)> {
    let line = status.lines().find_map(|line| line.strip_prefix("Uid:"))?;
    let mut fields = line.split_whitespace().map(str::parse);
    Some((fields.next()?.ok()?, fields.next()?.ok()?))
}

/// A process can choose its name, so it is cut and freed of control characters.
pub fn printable_name(name: &str) -> String {
    let printable = |c: char| if c.is_control() { '?' } else { c };
    let name: String = name.chars().map(printable).take(MAX_NAME_CHARS).collect();
    match name.trim() {
        "" => "?".to_owned(),
        name => name.to_owned(),
    }
}
