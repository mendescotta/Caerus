// SPDX-License-Identifier: GPL-3.0-or-later
//! How old the firmware metadata is, and refreshing it.
use super::FwRemote;

/// Metadata older than this is reported stale.
pub const STALE_AFTER_SECS: u64 = 24 * 60 * 60;

/// `FwupdRemoteKind`: a remote whose metadata is downloaded.
const REMOTE_KIND_DOWNLOAD: u32 = 1;

/// How fresh the metadata of the enabled download remotes is, judged by the
/// worst one (a missing cache beats any age).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MetadataAge {
    /// No enabled download remote: there is nothing to refresh.
    NoRemotes,
    /// This remote has no downloaded metadata.
    Missing(String),
    /// Age in seconds of the stalest remote's metadata.
    Age { secs: u64, remote: String },
}

pub fn metadata_age(remotes: &[FwRemote], now: u64) -> MetadataAge {
    let mut worst = MetadataAge::NoRemotes;
    for remote in remotes
        .iter()
        .filter(|r| r.enabled && r.kind == REMOTE_KIND_DOWNLOAD)
    {
        // Like fwupd_remote_get_age(): a time in the future is unavailable.
        let missing = remote.modification_time == 0 || remote.modification_time > now;
        match (&worst, missing) {
            (MetadataAge::Missing(_), _) => {}
            (_, true) => worst = MetadataAge::Missing(remote.id.clone()),
            (current, false) => {
                let secs = now - remote.modification_time;
                let older = match current {
                    MetadataAge::Age { secs: known, .. } => secs > *known,
                    _ => true,
                };
                if older {
                    worst = MetadataAge::Age {
                        secs,
                        remote: remote.id.clone(),
                    };
                }
            }
        }
    }
    worst
}

impl MetadataAge {
    pub fn is_stale(&self) -> bool {
        match self {
            Self::NoRemotes => false,
            Self::Missing(_) => true,
            Self::Age { secs, .. } => *secs >= STALE_AFTER_SECS,
        }
    }

    /// The banner text, when the metadata is stale or missing or there is
    /// nothing to refresh.
    pub fn banner(&self) -> Option<String> {
        match self {
            Self::NoRemotes => Some(
                "No firmware remote that downloads metadata is enabled, so there is \
                 nothing to refresh"
                    .to_string(),
            ),
            Self::Missing(remote) => Some(format!(
                "Firmware metadata for \"{remote}\" has never been downloaded"
            )),
            Self::Age { secs, remote } if self.is_stale() => {
                let days = secs / STALE_AFTER_SECS;
                Some(format!(
                    "Firmware metadata for \"{remote}\" is {days} day{} old",
                    if days == 1 { "" } else { "s" }
                ))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefreshPlan {
    /// The refresh button stays disabled, for this reason.
    Disabled(&'static str),
    /// Run `fwupdmgr refresh`, with `--force` only for stale/missing data.
    Run { force: bool },
}

/// What a click on Refresh may do. `age` is `None` until the first load.
pub fn refresh_plan(age: Option<&MetadataAge>, cooling_down: bool) -> RefreshPlan {
    match age {
        None => RefreshPlan::Disabled("Firmware metadata has not been read yet"),
        Some(MetadataAge::NoRemotes) => {
            RefreshPlan::Disabled("No enabled firmware remote can be refreshed")
        }
        Some(_) if cooling_down => RefreshPlan::Disabled("Firmware metadata was just refreshed"),
        Some(age) => RefreshPlan::Run {
            force: age.is_stale(),
        },
    }
}

/// The ids of enabled download remotes whose metadata time advanced from
/// `before` to `after` (a missing cache counts as time 0).
pub fn advanced_remotes(before: &[FwRemote], after: &[FwRemote]) -> Vec<String> {
    let effective = |t: u64| if t == u64::MAX { 0 } else { t };
    after
        .iter()
        .filter(|r| r.enabled && r.kind == REMOTE_KIND_DOWNLOAD)
        .filter(|r| {
            let old = before
                .iter()
                .find(|b| b.id == r.id)
                .map_or(0, |b| effective(b.modification_time));
            effective(r.modification_time) > old
        })
        .map(|r| r.id.clone())
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshKind {
    Refreshed,
    /// Nothing to download; not a failure.
    UpToDate,
    Failed,
}

/// The status line after `fwupdmgr refresh`. Success only if some remote's
/// metadata time advanced. Recent (not stale) metadata that fwupdmgr
/// declines to download again, by exit status 2 or by exiting 0, is
/// "already up to date", not an error.
pub fn refresh_outcome(
    advanced: &[String],
    was_stale: bool,
    result: &Result<(), String>,
) -> (String, RefreshKind) {
    let up_to_date = || {
        (
            "Metadata is already up to date.".to_string(),
            RefreshKind::UpToDate,
        )
    };
    match result {
        // fwupdmgr refreshes remotes one by one: some may have advanced
        // before another failed. Keep the error visible and no cooldown.
        Err(message) if !advanced.is_empty() && !message.starts_with("Nothing to do") => (
            format!(
                "Only part of the metadata refresh finished (refreshed: {}): {message}",
                advanced.join(", ")
            ),
            RefreshKind::Failed,
        ),
        _ if !advanced.is_empty() => (
            format!("Firmware metadata refreshed ({}).", advanced.join(", ")),
            RefreshKind::Refreshed,
        ),
        Err(message) if !was_stale && message.starts_with("Nothing to do") => up_to_date(),
        Err(message) => (message.clone(), RefreshKind::Failed),
        Ok(()) if !was_stale => up_to_date(),
        Ok(()) => (
            "The refresh finished but did not update any firmware metadata.".to_string(),
            RefreshKind::Failed,
        ),
    }
}
