// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading the tables `flatpak` prints.
use super::FlatpakApp;

// --columns is available in Flatpak 1.2+. Flags checked against 1.18.6.
// Assumption: non-terminal --columns output is headerless TSV. This host has
// no populated installation to verify a real row. LC_ALL=C fixes size units;
// :full prevents ellipsization. Empty version/name fields must be preserved.
pub fn parse_flatpak_list(output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, None)
}

pub fn parse_remote_ls(remote: &str, output: &str) -> Vec<FlatpakApp> {
    parse_rows(output, Some(remote))
}

fn parse_rows(output: &str, remote: Option<&str>) -> Vec<FlatpakApp> {
    output
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            // id, name, version, branch, arch, [origin,] size
            let expected = if remote.is_some() { 6 } else { 7 };
            if fields.len() != expected || fields[0].is_empty() {
                return None;
            }
            Some(FlatpakApp {
                id: fields[0].into(),
                name: fields[1].into(),
                version: fields[2].into(),
                branch: fields[3].into(),
                arch: fields[4].into(),
                remote: remote.unwrap_or(fields[5]).into(),
                installed: remote.is_none(),
                installed_size: parse_size(fields[expected - 1]),
                meta: None,
            })
        })
        .collect()
}

pub(super) fn parse_size(value: &str) -> u64 {
    if let Ok(bytes) = value.trim().parse() {
        return bytes;
    }
    let mut fields = value.split_whitespace();
    let Some(number) = fields.next().and_then(|s| s.parse::<f64>().ok()) else {
        return 0;
    };
    let multiplier = match fields.next() {
        Some("B" | "bytes") => 1.0,
        Some("kB" | "KB") => 1e3,
        Some("MB") => 1e6,
        Some("GB") => 1e9,
        Some("TB") => 1e12,
        Some("KiB") => 1024.0,
        Some("MiB") => 1_048_576.0,
        Some("GiB") => 1_073_741_824.0,
        _ => return 0,
    };
    if number.is_finite() && number >= 0.0 {
        (number * multiplier) as u64
    } else {
        0
    }
}
