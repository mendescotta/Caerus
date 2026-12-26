// SPDX-License-Identifier: GPL-3.0-or-later
//! Progress in the output of XBPS and APK.
use crate::event::Event;
use alloc::borrow::ToOwned;
use alloc::vec::Vec;

const PHASES: [(&str, &str); 4] = [
    ("Downloading packages", "Downloading"),
    ("Verifying package", "Verifying"),
    ("Checking package", "Checking"),
    ("Configuring unpacked", "Configuring"),
];
/// In the order in which they are looked for.
const XBPS_STAGES: [(&str, &str); 7] = [
    ("installed successfully", "Completed"),
    ("updated successfully", "Completed"),
    ("removed successfully", "Completed"),
    ("configuring", "Configuring"),
    ("unpacking", "Installing"),
    ("removing", "Removing"),
    ("Downloading", "Downloading"),
];
const APK_STAGES: [&str; 5] = [
    "Installing",
    "Upgrading",
    "Downgrading",
    "Reinstalling",
    "Purging",
];

pub fn observe(line: &str) -> Option<Event> {
    let line = line.trim();
    if let Some((_, stage)) = PHASES.iter().find(|(text, _)| line.contains(text)) {
        return Some(Event::Phase((*stage).to_owned()));
    }
    match line.split_once(": ") {
        Some((package, message)) if !package.contains(char::is_whitespace) => {
            observe_xbps(package, message)
        }
        _ => observe_apk(line),
    }
}

/// `name-version: message`
fn observe_xbps(package: &str, message: &str) -> Option<Event> {
    let (name, version) = package.rsplit_once('-')?;
    let stage = XBPS_STAGES.iter().find(|(text, _)| message.contains(text));
    let (_, stage) = stage?;
    let is_package = !name.is_empty() && version.starts_with(|c: char| c.is_ascii_digit());
    is_package.then(|| Event::Package {
        name: name.to_owned(),
        version: version.to_owned(),
        stage: (*stage).to_owned(),
    })
}

/// `(1/2) Installing name (version)`, printed before it happens.
fn observe_apk(line: &str) -> Option<Event> {
    let (_, rest) = line.strip_prefix('(')?.split_once(") ")?;
    let mut words = rest.split_whitespace();
    let stage = words.next().filter(|stage| APK_STAGES.contains(stage))?;
    Some(Event::Package {
        name: words.next()?.to_owned(),
        version: words.collect::<Vec<_>>().join(" "),
        stage: stage.to_owned(),
    })
}
