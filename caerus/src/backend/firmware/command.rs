// SPDX-License-Identifier: GPL-3.0-or-later
//! `fwupdmgr`: finding it, its arguments and its output.
use std::path::{Path, PathBuf};

/// The last `count` non-empty lines, joined for a one-line status.
pub fn tail_lines(lines: &[String], count: usize) -> String {
    let mut tail: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .rev()
        .take(count)
        .collect();
    tail.reverse();
    tail.join(" / ")
}

/// Device ids are hex digests; anything that could be read as an option or
/// carry odd characters is refused before reaching a command line.
pub fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A firmware version as fwupd reports it (`1.2.3`, `0x0102`, `1.2-rc1+b3`):
/// printable ASCII without spaces, never an option.
pub fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 128
        && !version.starts_with('-')
        && version.bytes().all(|b| b.is_ascii_graphic())
}

/// `fwupdmgr refresh [--force]`, only ever started by a click. `--force`
/// only when the metadata is stale or missing (see `refresh_plan`). No
/// `--assume-yes`: fwupdmgr asks before enabling a remote, and that
/// decision must not be made for the user.
pub fn refresh_args(force: bool) -> Vec<String> {
    let mut args = vec!["refresh".to_string()];
    if force {
        args.push("--force".to_string());
    }
    args
}

/// `fwupdmgr install <id> <version> --assume-yes --no-reboot-check`: installs
/// exactly the reviewed release (fu-util.c `fu_util_install` looks the
/// version up among the device's releases). The consent dialog has already
/// asked, including the disk-encryption acknowledgment that `--assume-yes`
/// would otherwise skip; the reboot prompt is replaced by our own notice.
///
/// Known limit: this names the release by version, so `fwupdmgr` resolves
/// the cabinet again itself (`fu_util_get_release_for_device_version`: the
/// first `GetReleases` entry whose version compares equal). `revalidate_install`
/// narrows that to "no other cabinet can match" right before launching, but a
/// metadata refresh between that check and fwupdmgr's own lookup cannot be
/// excluded. Closing it needs `fwupdmgr install <file> <device-id>` with a
/// cabinet Caerus downloaded and checksummed itself, which means rebuilding
/// libfwupd's download (`fwupd_remote_build_firmware_uri` mirror/base-URI
/// rules, local and directory remotes, Passim) without libfwupd; that is
/// deliberately not done here.
pub fn install_args(device_id: &str, version: &str) -> Option<Vec<String>> {
    (valid_device_id(device_id) && valid_version(version)).then(|| {
        vec![
            "install".to_string(),
            device_id.to_string(),
            version.to_string(),
            "--assume-yes".to_string(),
            "--no-reboot-check".to_string(),
        ]
    })
}

pub fn find_fwupdmgr(path: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join("fwupdmgr"))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

pub fn fwupdmgr_from_env() -> Option<PathBuf> {
    find_fwupdmgr(&std::env::var_os("PATH")?)
}

/// One output line made safe for a text view: the part after the last
/// carriage return (a progress redraw), ANSI escape sequences and other
/// control characters removed.
pub fn clean_log_line(raw: &str) -> String {
    let visible = raw.rsplit('\r').find(|s| !s.is_empty()).unwrap_or("");
    let mut out = String::with_capacity(visible.len());
    let mut chars = visible.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    // CSI: parameters and intermediates, then a final byte.
                    for next in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC: up to BEL or ST.
                    while let Some(next) = chars.next() {
                        if next == '\u{7}'
                            || (next == '\u{1b}' && chars.next_if_eq(&'\\').is_some())
                        {
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Splits a byte stream into lines at `\n`, cutting over-long lines at
/// `MAX_LINE` so one endless line cannot grow without bound.
#[derive(Default)]
pub struct LineSplitter {
    pending: Vec<u8>,
}

pub(super) const MAX_LINE: usize = 8192;

impl LineSplitter {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        let mut lines = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                lines.push(self.take());
            } else {
                self.pending.push(byte);
                if self.pending.len() >= MAX_LINE {
                    lines.push(self.take());
                }
            }
        }
        lines
    }

    pub fn finish(&mut self) -> Option<String> {
        (!self.pending.is_empty()).then(|| self.take())
    }

    fn take(&mut self) -> String {
        let line = clean_log_line(&String::from_utf8_lossy(&self.pending));
        self.pending.clear();
        line
    }
}

/// Plain-language result of a finished `fwupdmgr` run.
pub fn describe_exit(code: Option<i32>, timed_out: bool) -> Result<(), String> {
    if timed_out {
        return Err("fwupdmgr did not finish in time and was stopped".to_string());
    }
    match code {
        Some(0) => Ok(()),
        Some(2) => Err("Nothing to do: fwupd reports no update or no newer metadata".to_string()),
        Some(code) => Err(format!(
            "fwupdmgr failed (exit status {code}); see the details below"
        )),
        None => Err("fwupdmgr was stopped by a signal".to_string()),
    }
}
