// SPDX-License-Identifier: GPL-3.0-or-later
//! Rules that turn commands and helper output into package states, phases and
//! headlines. No widgets.
use crate::ui::widgets::PillKind;
use caerus_core::event::Event;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ResultState {
    Pending,
    Working,
    Completed,
    Interrupted,
    NotProcessed,
}

impl ResultState {
    pub(super) fn finish(self, success: bool) -> Self {
        match self {
            Self::Working | Self::Pending if success => Self::Completed,
            Self::Working => Self::Interrupted,
            Self::Pending => Self::NotProcessed,
            other => other,
        }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Working => "Working",
            Self::Completed => "Completed",
            Self::Interrupted => "Failed or interrupted — inspect log",
            Self::NotProcessed => "Not processed",
        }
    }
}

impl ResultState {
    pub(super) fn pill(self) -> (&'static str, PillKind) {
        match self {
            Self::Pending => ("Pending", PillKind::Neutral),
            Self::Working => ("Working", PillKind::Accent),
            Self::Completed => ("Completed", PillKind::Done),
            Self::Interrupted => ("Failed", PillKind::Failed),
            Self::NotProcessed => ("Not processed", PillKind::Warn),
        }
    }
}

/// The phases shown as chips in the overall card, in order.
pub(super) fn phase_plan(commands: &[String]) -> Vec<&'static str> {
    let verbs: Vec<&str> = commands
        .iter()
        .map(|c| c.split_once(' ').map_or(c.as_str(), |(verb, _)| verb))
        .collect();
    let installs = |v: &&str| {
        matches!(
            *v,
            "INSTALL"
                | "INSTALL_FORCE"
                | "UPDATE"
                | "UPGRADE"
                | "REINSTALL"
                | "FLATPAK_INSTALL"
                | "FLATPAK_UPDATE"
        )
    };
    if verbs.iter().any(installs) {
        vec!["Download", "Install"]
    } else if !verbs.is_empty()
        && verbs.iter().all(|v| {
            matches!(
                *v,
                "REMOVE" | "REMOVE_FORCE" | "PURGE" | "PURGE_FORCE" | "FLATPAK_REMOVE"
            )
        })
    {
        vec!["Remove"]
    } else if !verbs.is_empty() && verbs.iter().all(|v| *v == "SYNC") {
        vec!["Refresh"]
    } else {
        vec!["Run"]
    }
}

/// Which chip a reported stage belongs to.
pub(super) fn phase_for_stage(stage: &str, plan: &[&str]) -> usize {
    let wanted = match stage {
        "Downloading" | "Verifying" | "Checking" => "Download",
        "Removing" | "Purging" => "Remove",
        _ => "Install",
    };
    plan.iter()
        .position(|p| *p == wanted)
        .unwrap_or(plan.len().saturating_sub(1))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ChipState {
    Idle,
    Active,
    Done,
    Failed,
}

pub(super) fn phase_chip_state(index: usize, current: usize) -> ChipState {
    match index.cmp(&current) {
        std::cmp::Ordering::Less => ChipState::Done,
        std::cmp::Ordering::Equal => ChipState::Active,
        std::cmp::Ordering::Greater => ChipState::Idle,
    }
}

/// Mid-run chip state, derived from every row's own (state, phase) instead
/// of a single ratchet: a phase beyond anything reported yet is Idle, a
/// phase some row is currently working in is Active even if other rows are
/// further along, and a reached phase with nothing currently in it is Done.
pub(super) fn phase_chip_state_for_rows(
    index: usize,
    furthest: usize,
    mut rows: impl Iterator<Item = (ResultState, usize)>,
) -> ChipState {
    if index > furthest {
        return ChipState::Idle;
    }
    let active_here = rows.any(|(state, phase)| state == ResultState::Working && phase == index);
    if active_here {
        ChipState::Active
    } else {
        ChipState::Done
    }
}

/// After the command ends: success completes every phase, a failure marks the
/// phase it stopped in.
pub(super) fn final_chip_state(index: usize, current: usize, success: bool) -> ChipState {
    if success {
        ChipState::Done
    } else {
        match phase_chip_state(index, current) {
            ChipState::Active => ChipState::Failed,
            other => other,
        }
    }
}

pub(super) fn requested_names(commands: &[String]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for command in commands {
        let command = command
            .split_once(" @EXPECT ")
            .map_or(command.as_str(), |(cmd, _)| cmd);
        let (verb, rest) = command.split_once(' ').unwrap_or((command, ""));
        // Forced variants target the same packages as their plain verbs.
        let verb = verb.strip_suffix("_FORCE").unwrap_or(verb);
        if [
            "INSTALL",
            "UPDATE",
            "REMOVE",
            "PURGE",
            "HOLD",
            "UNHOLD",
            "REINSTALL",
            "RECONFIGURE",
        ]
        .contains(&verb)
        {
            names.extend(rest.split_whitespace().map(str::to_owned));
        } else if let Some(app) = flatpak_requested_app(verb, rest) {
            names.insert(app);
        }
    }
    names.into_iter().collect()
}

#[derive(Default)]
pub(super) struct ProgressSource {
    structured: bool,
}

impl ProgressSource {
    pub(super) fn event(&mut self, line: &str) -> Option<Event> {
        if line.starts_with("READY ") {
            self.structured |= line
                .split_ascii_whitespace()
                .any(|token| token == "progress=1");
        }
        if let Some(event) = Event::parse(line) {
            // Earlier helpers emit Command before any package logs, even
            // when READY did not advertise structured progress.
            self.structured = true;
            return Some(event);
        }
        if self.structured {
            return None;
        }
        if line == "OK" {
            return Some(Event::Finished(true));
        }
        caerus_core::observe::observe(line.strip_prefix("LOG ")?)
    }
}

/// The application a Flatpak transaction line acts on, named the way its
/// progress events name it (`flatpak_progress::ref_id`). Parsed with the
/// shared command protocol, so `FLATPAK_INSTALL <remote> <ref>`'s remote
/// never becomes a package row and a branch-qualified ref
/// (`org.example.App//stable`) doesn't get a row of its own beside the one
/// its progress events report against. Remote management has no rows.
#[cfg(feature = "flatpak")]
fn flatpak_requested_app(verb: &str, rest: &str) -> Option<String> {
    use caerus_core::flatpak::Command;
    let app_ref = match Command::parse(verb, rest)?.ok()? {
        Command::Install { app, .. } | Command::Update { app } | Command::Remove { app } => app,
        Command::AddRemote { .. } | Command::RemoveRemote { .. } => return None,
    };
    let id = crate::backend::flatpak_progress::ref_id(app_ref);
    (!id.is_empty()).then(|| id.to_string())
}

/// Without the Flatpak backend no `FLATPAK_*` line is ever submitted.
#[cfg(not(feature = "flatpak"))]
fn flatpak_requested_app(_verb: &str, _rest: &str) -> Option<String> {
    None
}

pub(super) const WAITING_FOR_AUTHORIZATION: &str = "Waiting for authorization…";

pub(super) const STARTING: &str = "Starting…";

pub(super) const APPLYING: &str = "Applying changes…";

pub(super) fn initial_status(may_need_authorization: bool) -> &'static str {
    if may_need_authorization {
        WAITING_FOR_AUTHORIZATION
    } else {
        STARTING
    }
}

/// The headline once `event` arrives while the dialog shows `current`.
/// Only the native helper sends `Command`; Flatpak reports `Package` and
/// `Phase` alone, so either of those also ends the wait.
pub(super) fn status_after(current: &str, event: &Event) -> Option<&'static str> {
    match event {
        Event::Command { .. } => Some(APPLYING),
        Event::Phase(_) | Event::Package { .. } | Event::Progress(_)
            if current == WAITING_FOR_AUTHORIZATION || current == STARTING =>
        {
            Some(APPLYING)
        }
        _ => None,
    }
}
