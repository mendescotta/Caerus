// SPDX-License-Identifier: GPL-3.0-or-later
use super::progress::{
    final_chip_state, initial_status, phase_chip_state, phase_chip_state_for_rows, phase_for_stage,
    phase_plan, requested_names, status_after, ChipState, ProgressSource, ResultState, APPLYING,
    STARTING, WAITING_FOR_AUTHORIZATION,
};
use super::*;
use crate::backend::transaction::Transaction;
use caerus_core::event::Event;

#[test]
fn flatpak_progress_ends_the_authorization_wait() {
    let package = Event::Package {
        name: "org.example.App".into(),
        version: String::new(),
        stage: "Installing".into(),
    };
    let phase = Event::Phase("Downloading".into());
    for initial in [initial_status(true), initial_status(false)] {
        assert_eq!(status_after(initial, &package), Some(APPLYING));
        assert_eq!(status_after(initial, &phase), Some(APPLYING));
    }
    assert_eq!(status_after(APPLYING, &package), None);
    assert_eq!(status_after("Finished successfully.", &phase), None);
    assert_eq!(
        status_after(WAITING_FOR_AUTHORIZATION, &Event::Finished(true)),
        None
    );
}

#[test]
fn helper_commands_still_mark_the_batch_applying() {
    let command = Event::Command {
        verb: "INSTALL".into(),
        names: vec!["a".into()],
    };
    assert_eq!(
        status_after(WAITING_FOR_AUTHORIZATION, &command),
        Some(APPLYING)
    );
}

#[test]
fn sessions_without_authorization_do_not_claim_to_wait_for_it() {
    assert_eq!(initial_status(true), WAITING_FOR_AUTHORIZATION);
    assert_eq!(initial_status(false), STARTING);
}
#[test]
fn reviewed_plan_is_not_a_package_row() {
    assert_eq!(
        requested_names(&["INSTALL a @EXPECT a-1_1:install".into()]),
        ["a"]
    );
}

#[test]
fn partial_failure_preserves_completed_and_unprocessed_states() {
    assert_eq!(ResultState::Completed.finish(false), ResultState::Completed);
    assert_eq!(ResultState::Working.finish(false), ResultState::Interrupted);
    assert_eq!(
        ResultState::Pending.finish(false),
        ResultState::NotProcessed
    );
}
#[test]
fn command_targets_exclude_repository_urls_and_deduplicate() {
    assert_eq!(
        requested_names(&[
            "INSTALL foo bar".into(),
            "REMOVE foo".into(),
            "ADDREPO https://example.org".into()
        ]),
        vec!["bar", "foo"]
    );
}
#[cfg(feature = "flatpak")]
#[test]
fn flatpak_commands_contribute_their_package_name() {
    assert_eq!(
        requested_names(&[
            "FLATPAK_INSTALL flathub org.example.App".into(),
            "FLATPAK_UPDATE org.example.Other//stable".into(),
            "FLATPAK_REMOVE app/org.example.App/x86_64/stable".into(),
            "FLATPAK_REMOTE_REMOVE flathub".into(),
        ]),
        vec!["org.example.App", "org.example.Other"]
    );
}
#[cfg(feature = "flatpak")]
#[test]
fn flatpak_install_names_only_the_app_not_its_remote_or_branch() {
    // The real shape `flatpak::install_command` produces. The row must
    // be the ID progress events report (`flatpak_progress::ref_id`).
    assert_eq!(
        requested_names(&["FLATPAK_INSTALL flathub org.example.App//stable".into()]),
        vec!["org.example.App"]
    );
    assert!(
        requested_names(&["FLATPAK_INSTALL flathub".into()]).is_empty(),
        "a malformed line names no package"
    );
}
#[test]
fn forced_commands_still_list_their_packages() {
    assert_eq!(
        requested_names(&[
            "REMOVE_FORCE foo bar".into(),
            "PURGE_FORCE baz".into(),
            "INSTALL_FORCE qux".into(),
        ]),
        vec!["bar", "baz", "foo", "qux"]
    );
}
#[test]
fn whole_system_commands_have_no_package_rows() {
    assert!(requested_names(&["SYNC".into(), "UPGRADE".into(), "CLEANCACHE".into()]).is_empty());
    assert!(requested_names(&["INSTALL".into()]).is_empty());
}
#[test]
fn phase_plan_follows_the_command_verbs() {
    let plan =
        |cmds: &[&str]| phase_plan(&cmds.iter().map(|c| (*c).to_string()).collect::<Vec<_>>());
    assert_eq!(plan(&["INSTALL foo"]), ["Download", "Install"]);
    assert_eq!(plan(&["UPGRADE"]), ["Download", "Install"]);
    assert_eq!(plan(&["REMOVE foo", "PURGE bar"]), ["Remove"]);
    assert_eq!(plan(&["SYNC"]), ["Refresh"]);
    assert_eq!(plan(&["CLEANCACHE"]), ["Run"]);
    assert_eq!(plan(&[]), ["Run"]);
    assert_eq!(
        plan(&["FLATPAK_INSTALL org.example.App"]),
        ["Download", "Install"]
    );
    assert_eq!(
        plan(&["FLATPAK_UPDATE org.example.App"]),
        ["Download", "Install"]
    );
    assert_eq!(plan(&["FLATPAK_REMOVE org.example.App"]), ["Remove"]);
}

#[test]
fn streams_use_one_source_for_package_and_completion_events() {
    let log = "LOG foo-2.0_1: installed successfully.";
    let package = "EVENT 1\tpackage\tfoo\t2.0_1\tCompleted";
    let finished = "EVENT 1\tfinished\tok";
    let command = "EVENT 1\tcommand\tINSTALL\tfoo";
    for lines in [
        vec!["READY", log, "OK"],
        vec!["READY", command, log, package, finished, "OK"],
        vec![
            "READY backend=xbps progress=1",
            log,
            package,
            finished,
            "OK",
        ],
    ] {
        let mut source = ProgressSource::default();
        let events: Vec<_> = lines
            .into_iter()
            .filter_map(|line| source.event(line))
            .collect();
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Package { .. }))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, Event::Finished(true)))
                .count(),
            1
        );
    }
}

#[test]
fn stages_map_to_phases_and_chips_progress() {
    let plan = ["Download", "Install"];
    assert_eq!(phase_for_stage("Downloading", &plan), 0);
    assert_eq!(phase_for_stage("Verifying", &plan), 0);
    assert_eq!(phase_for_stage("Installing", &plan), 1);
    assert_eq!(phase_for_stage("Removing", &plan), 1);
    assert_eq!(phase_for_stage("Removing", &["Remove"]), 0);
    assert_eq!(phase_for_stage("Configuring", &["Run"]), 0);
    assert_eq!(phase_chip_state(0, 1), ChipState::Done);
    assert_eq!(phase_chip_state(1, 1), ChipState::Active);
    assert_eq!(phase_chip_state(2, 1), ChipState::Idle);
    assert_eq!(final_chip_state(1, 1, true), ChipState::Done);
    assert_eq!(final_chip_state(1, 1, false), ChipState::Failed);
    assert_eq!(final_chip_state(0, 1, false), ChipState::Done);
    assert_eq!(final_chip_state(2, 1, false), ChipState::Idle);
}
#[test]
fn overlapping_packages_keep_an_earlier_phase_active() {
    // One package has reached Install (phase 1, furthest=1) while
    // another is still Working in Download (phase 0): phase 0 must stay
    // Active, not freeze as Done just because something moved ahead.
    let rows = vec![
        (ResultState::Working, 1usize),
        (ResultState::Working, 0usize),
    ];
    assert_eq!(
        phase_chip_state_for_rows(0, 1, rows.clone().into_iter()),
        ChipState::Active
    );
    assert_eq!(
        phase_chip_state_for_rows(1, 1, rows.clone().into_iter()),
        ChipState::Active
    );
    assert_eq!(
        phase_chip_state_for_rows(2, 1, rows.into_iter()),
        ChipState::Idle
    );
    // Once nothing is left working in the earlier phase, it reads Done.
    let rows = vec![(ResultState::Completed, 0usize), (ResultState::Working, 1)];
    assert_eq!(
        phase_chip_state_for_rows(0, 1, rows.into_iter()),
        ChipState::Done
    );
}

#[test]
fn success_completes_every_unfinished_row() {
    assert_eq!(ResultState::Pending.finish(true), ResultState::Completed);
    assert_eq!(ResultState::Working.finish(true), ResultState::Completed);
    assert_eq!(
        ResultState::NotProcessed.finish(true),
        ResultState::NotProcessed
    );
}

/// Exercises the real transaction pipe and history writer with an unprivileged
/// fixture. Called by the one display test so GTK stays on one test thread.
pub(crate) fn smoke_test_transaction_history() {
    // The package results must fit their rows; spare dialog height belongs to
    // the visible log, including after a failed transaction.
    fn check_layout(widget: &gtk::Widget) {
        if widget.widget_name() == "transaction-packages" {
            assert!(
                widget.height() <= 144,
                "package results must not reserve blank space"
            );
        }
        if widget.widget_name() == "transaction-log" {
            assert!(
                widget.is_visible() && widget.height() >= 150,
                "a failed transaction must show its output ({} high)",
                widget.height()
            );
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            check_layout(&current);
            child = current.next_sibling();
        }
    }
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("caerus-ui-transaction-{}", std::process::id()));
    // The helper trust check rejects group-writable ancestors; do not depend
    // on the caller's umask or reuse a directory left by another process.
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launcher = root.join("pkexec");
    std::fs::write(&launcher, "#!/bin/sh\nexec \"$@\"\n").unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    let helper = root.join("helper");
    std::fs::write(
        &helper,
        r#"#!/bin/sh
printf 'READY backend=BACKEND progress=1\n'
while IFS= read -r command; do
    case "$command" in
        QUIT) exit 0 ;;
        'INSTALL foo bar')
            printf 'EVENT 1\tcommand\tINSTALL\tfoo bar\n'
            printf 'LOG foo-2.0_1: installed successfully.\n'
            printf 'EVENT 1\tpackage\tfoo\t2.0_1\tCompleted\n'
            printf 'EVENT 1\tpackage\tdependency\t1.0_1\tConfiguring\n'
            printf 'LOG simulated dependency configuration failure\n'
            printf 'EVENT 1\tfinished\terror\n'
            printf 'ERROR fixture failed\n' ;;
    esac
done
"#
        .replace(
            "BACKEND",
            if cfg!(feature = "apk") { "apk" } else { "xbps" },
        ),
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let data = std::env::var_os("XDG_DATA_HOME");
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    let transaction = Transaction::with_fixture(launcher, helper);
    let session: Rc<dyn Session> = Rc::new(transaction.clone());
    let finished = Rc::new(Cell::new(None));
    let result = finished.clone();
    run_inner(
        None,
        &session,
        &["INSTALL foo bar".into()],
        "Fixture transaction",
        "foo · 1.0_1 → 2.0_1".into(),
        move |success| result.set(Some(success)),
        false,
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let context = glib::MainContext::default();
    while finished.get().is_none() && std::time::Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // Let the dialog re-measure after the failure revealed its output.
    for _ in 0..30 {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let entries = crate::backend::history::load();
    transaction.shutdown();
    for widget in gtk::Window::list_toplevels() {
        if let Ok(window) = widget.downcast::<gtk::Window>() {
            if window.title().as_deref() == Some("Fixture transaction") {
                check_layout(window.upcast_ref());
                window.destroy();
            }
        }
    }
    if let Some(data) = data {
        std::env::set_var("XDG_DATA_HOME", data);
    } else {
        std::env::remove_var("XDG_DATA_HOME");
    }
    std::fs::remove_dir_all(root).unwrap();
    assert_eq!(finished.get(), Some(false));
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0].changes.contains("foo · Completed"),
        "fixture changes: {}; log: {}",
        entries[0].changes,
        entries[0].log
    );
    assert!(entries[0].changes.contains("bar · Not processed"));
    assert!(entries[0]
        .changes
        .contains("dependency · Failed or interrupted"));
    assert!(entries[0].changes.contains("1.0_1 → 2.0_1"));
    assert!(entries[0]
        .log
        .contains("simulated dependency configuration failure"));
}
