// SPDX-License-Identifier: GPL-3.0-or-later

use crate::backend::transaction_preview::{PreviewOp, TransactionError, TransactionPreview};
use std::collections::VecDeque;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplyKind {
    Install,
    Update,
    Remove,
    Purge,
}

pub(super) struct ApplyStep {
    pub(super) kind: ApplyKind,
    pub(super) command: String,
    pub(super) names: Vec<String>,
    pub(super) install_count: usize,
}

impl ApplyStep {
    fn new(kind: ApplyKind, names: Vec<String>, install_count: usize) -> Self {
        let verb = match kind {
            ApplyKind::Install => "INSTALL",
            ApplyKind::Update => "UPDATE",
            ApplyKind::Remove => "REMOVE",
            ApplyKind::Purge => "PURGE",
        };
        Self {
            kind,
            command: format!("{verb} {}", names.join(" ")),
            names,
            install_count,
        }
    }

    pub(super) fn preview_ops(&self) -> Vec<PreviewOp> {
        self.names
            .iter()
            .map(|name| match self.kind {
                // The helper uses xbps-install for both new and installed packages.
                ApplyKind::Install => PreviewOp::Install(name.clone()),
                ApplyKind::Update => PreviewOp::Update(name.clone()),
                ApplyKind::Remove => PreviewOp::Remove(name.clone()),
                ApplyKind::Purge => PreviewOp::Purge(name.clone()),
            })
            .collect()
    }
}

pub(super) fn apply_steps(
    installs: Vec<String>,
    upgrades: Vec<String>,
    removes: Vec<String>,
    purges: Vec<String>,
) -> VecDeque<ApplyStep> {
    let mut steps = VecDeque::new();
    let install_count = installs.len();
    if cfg!(feature = "apk") {
        if !installs.is_empty() {
            let install_count = installs.len();
            steps.push_back(ApplyStep::new(ApplyKind::Install, installs, install_count));
        }
        if !upgrades.is_empty() {
            steps.push_back(ApplyStep::new(ApplyKind::Update, upgrades, 0));
        }
    } else {
        let install_names: Vec<String> = installs.into_iter().chain(upgrades).collect();
        if !install_names.is_empty() {
            steps.push_back(ApplyStep::new(
                ApplyKind::Install,
                install_names,
                install_count,
            ));
        }
    }
    if !removes.is_empty() {
        steps.push_back(ApplyStep::new(ApplyKind::Remove, removes, 0));
    }
    if !purges.is_empty() {
        steps.push_back(ApplyStep::new(ApplyKind::Purge, purges, 0));
    }
    steps
}

pub(super) struct ApplyFlow {
    pub(super) steps: VecDeque<ApplyStep>,
    pub(super) completed: usize,
    pub(super) failed: usize,
    pub(super) stopped: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplyEvent {
    CommandSucceeded,
    CommandFailed,
    ConfirmationCancelled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ApplyDecision {
    Continue,
    Stop,
}

impl ApplyFlow {
    pub(super) fn next_step(&mut self) -> Option<ApplyStep> {
        if self.stopped {
            return None;
        }
        self.steps.pop_front()
    }

    pub(super) fn record_event(&mut self, event: ApplyEvent) -> ApplyDecision {
        match event {
            ApplyEvent::CommandSucceeded => {
                self.completed += 1;
                ApplyDecision::Continue
            }
            ApplyEvent::CommandFailed => {
                self.failed += 1;
                self.stopped = true;
                ApplyDecision::Stop
            }
            ApplyEvent::ConfirmationCancelled => {
                self.stopped = true;
                ApplyDecision::Stop
            }
        }
    }
}

/// Carry every displayed action to the helper's transaction confirmation.
pub(super) fn reviewed_command(
    command: &str,
    preview: Option<&Result<TransactionPreview, TransactionError>>,
) -> String {
    use crate::backend::transaction_preview::TransAction;
    let entries = preview
        .and_then(|result| result.as_ref().ok())
        .map(|plan| {
            plan.items
                .iter()
                .map(|item| {
                    let action = match item.action {
                        TransAction::Install => "install",
                        TransAction::Update => "update",
                        TransAction::Reinstall => "reinstall",
                        TransAction::Remove => "remove",
                        TransAction::Configure => "configure",
                        TransAction::Hold => "hold",
                        TransAction::Download => "download",
                        #[cfg(feature = "xbps")]
                        TransAction::Unknown => "unknown",
                    };
                    format!("{}-{}:{action}", item.pkgname, item.pkgver)
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default();
    format!(
        "{command} @EXPECT {}",
        if entries.is_empty() {
            "empty"
        } else {
            &entries
        }
    )
}

/// The changes a preview lists, as text; empty without a usable preview.
pub(super) fn previewed_changes(
    preview: Option<&Result<TransactionPreview, TransactionError>>,
) -> String {
    preview
        .and_then(|result| result.as_ref().ok())
        .map_or_else(String::new, TransactionPreview::changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn three_step_flow() -> ApplyFlow {
        ApplyFlow {
            steps: apply_steps(
                vec!["install-me".into()],
                vec![],
                vec!["remove-me".into()],
                vec!["purge-me".into()],
            ),
            completed: 0,
            failed: 0,
            stopped: false,
        }
    }

    #[test]
    fn successful_apply_step_allows_next_group() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::CommandSucceeded),
            ApplyDecision::Continue
        );
        assert_eq!(flow.next_step().unwrap().command, "REMOVE remove-me");
        assert_eq!(flow.completed, 1);
        assert_eq!(flow.failed, 0);
    }

    #[test]
    fn failed_apply_step_stops_before_remaining_groups() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::CommandFailed),
            ApplyDecision::Stop
        );
        assert!(flow.next_step().is_none());
        assert_eq!(flow.steps.len(), 2);
        assert_eq!(flow.completed, 0);
        assert_eq!(flow.failed, 1);
    }

    #[test]
    fn cancelled_apply_stops_with_remaining_groups_untouched() {
        let mut flow = three_step_flow();
        assert_eq!(flow.next_step().unwrap().command, "INSTALL install-me");
        assert_eq!(
            flow.record_event(ApplyEvent::ConfirmationCancelled),
            ApplyDecision::Stop
        );
        assert!(flow.next_step().is_none());
        assert_eq!(flow.steps.len(), 2);
        assert_eq!(flow.completed, 0);
        assert_eq!(flow.failed, 0);
    }

    #[test]
    fn apply_groups_match_separate_helper_transactions() {
        let mut steps = apply_steps(
            vec!["new".into()],
            vec!["old".into()],
            vec!["remove-me".into()],
            vec!["purge-me".into()],
        );
        let install = steps.pop_front().unwrap();
        if cfg!(feature = "apk") {
            assert_eq!(install.command, "INSTALL new");
            assert_eq!(install.install_count, 1);
            assert!(
                matches!(install.preview_ops().as_slice(), [PreviewOp::Install(name)] if name == "new")
            );

            let update = steps.pop_front().unwrap();
            assert_eq!(update.command, "UPDATE old");
            assert!(matches!(
                update.preview_ops().as_slice(),
                [PreviewOp::Update(name)] if name == "old"
            ));
        } else {
            assert_eq!(install.command, "INSTALL new old");
            assert_eq!(install.install_count, 1);
            assert!(matches!(install.preview_ops().as_slice(),
                [PreviewOp::Install(a), PreviewOp::Install(b)] if a == "new" && b == "old"));
        }

        let remove = steps.pop_front().unwrap();
        assert_eq!(remove.command, "REMOVE remove-me");
        assert!(
            matches!(remove.preview_ops().as_slice(), [PreviewOp::Remove(name)] if name == "remove-me")
        );

        let purge = steps.pop_front().unwrap();
        assert_eq!(purge.command, "PURGE purge-me");
        assert!(
            matches!(purge.preview_ops().as_slice(), [PreviewOp::Purge(name)] if name == "purge-me")
        );
        assert!(steps.is_empty());
    }

    #[test]
    fn apply_omits_empty_groups() {
        let steps = apply_steps(vec![], vec![], vec!["remove-me".into()], vec![]);
        assert_eq!(steps.len(), 1);
        assert_eq!(steps.front().unwrap().command, "REMOVE remove-me");
    }
}
