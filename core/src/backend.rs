// SPDX-License-Identifier: GPL-3.0-or-later
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    Xbps,
    Apk,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Xbps => "xbps",
            Self::Apk => "apk",
        }
    }

    /// Goes by the text of os-release, also for derivatives, and only then by
    /// which package manager is installed.
    pub fn detect(release: &str, has_tool: impl Fn(&str) -> bool) -> Option<Self> {
        if is_family(release, &["chimera", "alpine"]) {
            return Some(Self::Apk);
        }
        if is_family(release, &["void", "voidlinux"]) {
            return Some(Self::Xbps);
        }
        match (has_tool("xbps-install"), has_tool("apk")) {
            (true, false) => Some(Self::Xbps),
            (false, true) => Some(Self::Apk),
            _ => None,
        }
    }
}

fn is_family(release: &str, names: &[&str]) -> bool {
    release.lines().any(|line| {
        let ids = line.strip_prefix("ID=").or(line.strip_prefix("ID_LIKE="));
        let mut ids = ids
            .unwrap_or("")
            .trim_matches(['"', '\''])
            .split_whitespace();
        ids.any(|id| names.contains(&id))
    })
}
