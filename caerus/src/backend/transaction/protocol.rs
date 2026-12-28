// SPDX-License-Identifier: GPL-3.0-or-later
//! What the lines to and from the helper mean.
use std::io::BufReader;

/// Whether any command of a batch can write the native package database. The
/// configuration-file verbs only touch files under `/etc` and the Flatpak
/// verbs only touch Flatpak installations, so neither takes the guard.
pub(super) fn batch_touches_package_database(commands: &[String]) -> bool {
    commands.iter().any(|command| {
        let verb = command.split(' ').next().unwrap_or_default();
        !verb.starts_with("CONFNEW_") && !verb.starts_with("FLATPAK_")
    })
}

pub(super) enum CommandRequirements {
    Flatpak,
    Native,
    Reviewed,
}

impl CommandRequirements {
    pub(super) fn for_line(line: &str) -> Self {
        let mut words = line.split(' ');
        let verb = words.next().unwrap_or_default();
        if words.any(|word| word == "@EXPECT") {
            return Self::Reviewed;
        }
        match verb {
            "FLATPAK_INSTALL"
            | "FLATPAK_UPDATE"
            | "FLATPAK_REMOVE"
            | "FLATPAK_REMOTE_ADD"
            | "FLATPAK_REMOTE_REMOVE" => Self::Flatpak,
            // A new helper command requires native identification by default.
            _ => Self::Native,
        }
    }
}

/// The package manager this build drives; the helper must report the same.
pub(super) const EXPECTED_BACKEND: &str = if cfg!(feature = "apk") { "apk" } else { "xbps" };

/// Longest line read from the helper; oversized records are discarded.
pub(super) const MAX_LINE_BYTES: usize = 64 * 1024;

/// Calls `f` for each line of `reader` until EOF or `f` returns `false`,
/// replacing invalid UTF-8 instead of ending the stream at the first bad line.
pub(super) fn for_each_line_lossy(reader: impl std::io::Read, mut f: impl FnMut(String) -> bool) {
    use std::io::{BufRead, Read};
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        let mut limited = (&mut reader).take(MAX_LINE_BYTES as u64);
        match limited.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if buf.len() == MAX_LINE_BYTES && !buf.ends_with(b"\n") {
            // Discard the rest of this physical record. A continuation of a
            // LOG record can never become a separate protocol response.
            if reader.skip_until(b'\n').is_err() {
                return;
            }
            if !f("LOG Oversized helper record omitted".into()) {
                return;
            }
            continue;
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if !f(String::from_utf8_lossy(&buf).into_owned()) {
            return;
        }
    }
}

pub(super) fn command_is_safe(command: &str) -> bool {
    !command.chars().any(char::is_control)
}

pub(super) fn diagnostic_line(line: &str) -> String {
    format!("LOG {line}")
}
