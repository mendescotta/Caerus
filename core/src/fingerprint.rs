// SPDX-License-Identifier: GPL-3.0-or-later
//! Fingerprints of XBPS repository keys, as xbps-install shows them.
use alloc::string::String;

pub fn parse(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    let is_plain = |c: char| c.is_ascii_hexdigit() || c == ':';
    let is_fingerprint = text.len() >= 8 && text.contains(':') && text.chars().all(is_plain);
    is_fingerprint.then_some(text)
}

pub fn find(line: &str) -> Option<String> {
    let (_, text) = line.split_once("Fingerprint:")?;
    parse(text)
}
