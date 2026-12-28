// SPDX-License-Identifier: GPL-3.0-or-later
use super::helper_path::{helper_is_trusted_under, owner_is_trusted};
use super::protocol::{
    batch_touches_package_database, command_is_safe, diagnostic_line, for_each_line_lossy,
    EXPECTED_BACKEND, MAX_LINE_BYTES,
};
use super::*;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[test]
fn configuration_file_batches_do_not_suppress_database_events() {
    let confnew = |v: &str| format!("{v} /etc/a.conf.new-1_1 1:2:3:4:5");
    assert!(!batch_touches_package_database(&[confnew(
        "CONFNEW_DISCARD"
    )]));
    assert!(!batch_touches_package_database(&[
        confnew("CONFNEW_ACCEPT"),
        confnew("CONFNEW_DISCARD")
    ]));
    assert!(batch_touches_package_database(&[
        "INSTALL hello".to_string()
    ]));
    assert!(batch_touches_package_database(&[
        confnew("CONFNEW_ACCEPT"),
        "REMOVE hello".to_string()
    ]));
}

#[test]
fn flatpak_only_batches_leave_pending_database_events_intact() {
    use crate::backend::db_watch::{txn_activity, ChangeTracker, Step};
    let flatpak = |v: &str| format!("{v} flathub org.example.App");
    assert!(!batch_touches_package_database(&[flatpak(
        "FLATPAK_INSTALL"
    )]));
    assert!(!batch_touches_package_database(&[
        flatpak("FLATPAK_UPDATE"),
        flatpak("FLATPAK_REMOVE"),
        "FLATPAK_REMOTE_ADD flathub https://example.org/f.flatpakrepo".to_string(),
    ]));
    assert!(batch_touches_package_database(&[
        flatpak("FLATPAK_UPDATE"),
        "UPDATE hello".to_string()
    ]));

    let tracker = ChangeTracker::default();
    let activity = txn_activity();
    assert!(tracker.on_event(0, &activity));
    let txn = Transaction::without_poll();
    // Busy: the batch is queued without spawning a helper.
    txn.inner.state.set(TxnState::Busy);
    txn.run_batch(vec![flatpak("FLATPAK_UPDATE")], |_| {});
    assert!(!activity.running());
    assert_eq!(activity.last_end(), None);
    assert_eq!(tracker.step(60_000, &activity, false), Step::Reload);
}

#[test]
fn stderr_cannot_complete_or_advance_a_batch() {
    let txn = Transaction::without_poll();
    txn.inner.state.set(TxnState::Busy);
    let result = Rc::new(Cell::new(None));
    let callback = result.clone();
    txn.inner.batches.borrow_mut().push_back(Batch {
        commands: VecDeque::from(["REMOVE next".into()]),
        on_finished: Some(Box::new(move |ok| callback.set(Some(ok)))),
    });
    for line in ["OK", "READY", "ERROR diagnostic", "EVENT 1\tfinished\tok"] {
        txn.handle_line(&diagnostic_line(line));
    }
    assert_eq!(result.get(), None);
    assert_eq!(txn.inner.state.get(), TxnState::Busy);
    assert_eq!(txn.inner.batches.borrow()[0].commands.len(), 1);
    txn.fail_all_batches();
    assert_eq!(result.get(), Some(false));
}

#[test]
fn oversized_records_never_become_protocol_lines() {
    let mut input = b"LOG ".to_vec();
    input.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 10));
    input.extend(b"\nOK\nERROR tail\n");
    let mut lines = Vec::new();
    for_each_line_lossy(&input[..], |line| {
        lines.push(line);
        true
    });
    assert_eq!(
        lines,
        ["LOG Oversized helper record omitted", "OK", "ERROR tail"]
    );
    // A continuation that happens to look like a response is dropped.
    let mut input = vec![b'x'; MAX_LINE_BYTES];
    input.extend(b"OK\n");
    let mut lines = Vec::new();
    for_each_line_lossy(&input[..], |line| {
        lines.push(line);
        true
    });
    assert_eq!(lines, ["LOG Oversized helper record omitted"]);
}

#[test]
fn native_commands_require_a_matching_helper_and_reviewed_capability() {
    let other_backend = if EXPECTED_BACKEND == "apk" {
        "xbps"
    } else {
        "apk"
    };
    let matching = format!("READY backend={EXPECTED_BACKEND}");
    let reviewed = format!("{matching} reviewed=1");
    let wrong = format!("READY backend={other_backend} reviewed=1");
    let ambiguous = format!("{matching} backend={other_backend} reviewed=1");
    let maintenance = "REMOVE_FORCE a";
    let planned = "INSTALL a @EXPECT a-1_1:install";
    for (ready, command, sends) in [
        ("READY", maintenance, false),
        ("READY reviewed=1", planned, false),
        (&wrong, maintenance, false),
        ("READY backend=unknown reviewed=1", planned, false),
        (&ambiguous, planned, false),
        (&matching, maintenance, true),
        (&matching, planned, false),
        (&reviewed, planned, true),
        ("READY", "FLATPAK_REMOVE org.example.App", true),
    ] {
        let txn = Transaction::without_poll();
        txn.inner.state.set(TxnState::Spawning);
        let mut child = Command::new("cat")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        *txn.inner.stdin.borrow_mut() = child.stdin.take();
        let results = Rc::new(RefCell::new(Vec::new()));
        for queued in [command, "SYNC"] {
            let results = results.clone();
            txn.run_batch(vec![queued.to_string()], move |ok| {
                results.borrow_mut().push(ok);
            });
        }

        txn.handle_line(ready);
        if sends && command.starts_with("FLATPAK_") {
            txn.handle_line("OK");
            assert_eq!(*results.borrow(), [true, false], "{ready}: {command}");
        } else if sends {
            // Add a barrier to prevent the end of the fixture initiating
            // a GLib idle timer shared with unrelated tests.
            txn.run_batch(vec!["VERIFY".into()], |_| {});
            txn.handle_line("OK");
            txn.handle_line("OK");
            assert_eq!(*results.borrow(), [true, true], "{ready}: {command}");
        } else {
            assert_eq!(*results.borrow(), [false, false], "{ready}: {command}");
        }
        txn.inner.stdin.borrow_mut().take();
        let output = child.wait_with_output().unwrap();
        let expected = if !sends {
            String::new()
        } else if command.starts_with("FLATPAK_") {
            format!("{command}\n")
        } else {
            format!("{command}\nSYNC\nVERIFY\n")
        };
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "{ready}"
        );
    }
}

/// Scratch directory under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("caerus-{name}-{}", std::process::id()));
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            let _ = std::fs::remove_dir_all(&dir);
        }
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn fixture_helper_is_trusted(root: &Path, path: &Path, allow_user_owned: bool) -> bool {
    let root = root.canonicalize().unwrap();
    let effective = crate::backend::user::effective_id().unwrap();
    helper_is_trusted_under(path, &root, effective, allow_user_owned)
}

#[test]
fn world_writable_helper_is_not_trusted() {
    let scratch = Scratch::new("helper-trust");
    let dir = &scratch.0;
    chmod(dir, 0o755);
    let helper = dir.join("caerus-helper");
    std::fs::write(&helper, "").unwrap();
    chmod(&helper, 0o755);
    assert!(fixture_helper_is_trusted(dir, &helper, true));
    chmod(&helper, 0o757);
    assert!(!fixture_helper_is_trusted(dir, &helper, true));
    assert!(!fixture_helper_is_trusted(dir, &dir.join("missing"), true));
}

#[test]
fn user_owned_helper_needs_explicit_opt_in() {
    let scratch = Scratch::new("helper-owner");
    let helper = scratch.0.join("caerus-helper");
    chmod(&scratch.0, 0o755);
    std::fs::write(&helper, "").unwrap();
    chmod(&helper, 0o755);
    assert!(fixture_helper_is_trusted(&scratch.0, &helper, true));
    let owner = std::fs::metadata(&helper).unwrap().uid();
    assert_eq!(
        fixture_helper_is_trusted(&scratch.0, &helper, false),
        owner == 0
    );
}

#[test]
fn user_owner_requires_opt_in_but_root_is_always_trusted() {
    assert!(owner_is_trusted(0, 1000, false));
    assert!(!owner_is_trusted(1000, 1000, false));
    assert!(owner_is_trusted(1000, 1000, true));
}

#[test]
fn writable_ancestor_directory_is_not_trusted() {
    let scratch = Scratch::new("helper-ancestor");
    let inner = scratch.0.join("bin");
    std::fs::create_dir(&inner).unwrap();
    chmod(&inner, 0o755);
    let helper = inner.join("caerus-helper");
    std::fs::write(&helper, "").unwrap();
    chmod(&helper, 0o755);
    chmod(&scratch.0, 0o755);
    assert!(fixture_helper_is_trusted(&scratch.0, &helper, true));
    chmod(&scratch.0, 0o777);
    assert!(!fixture_helper_is_trusted(&scratch.0, &helper, true));
}

#[test]
fn plain_commands_are_safe() {
    assert!(command_is_safe("SYNC"));
    assert!(command_is_safe("INSTALL foo bar-2.0"));
    assert!(command_is_safe("ADDREPO https://repo.example/current?a=b"));
    assert!(command_is_safe("INSTALL p\u{e4}ckage"));
    assert!(command_is_safe(""));
}

#[test]
fn malformed_batch_fails_before_any_command_is_sent() {
    let transaction = Transaction::new();
    let result = Rc::new(Cell::new(None));
    let callback = result.clone();
    transaction.run_batch(
        vec!["SYNC".into(), "INSTALL foo\nREMOVE bar".into()],
        move |success| callback.set(Some(success)),
    );
    assert_eq!(result.get(), Some(false));
    assert!(transaction.inner.batches.borrow().is_empty());
    assert!(transaction.inner.stdin.borrow().is_none());
}

#[test]
fn control_characters_are_rejected() {
    assert!(!command_is_safe("INSTALL foo\nREMOVE bar"));
    assert!(!command_is_safe("INSTALL foo\tbar"));
    assert!(!command_is_safe("INSTALL foo\u{0}"));
    assert!(!command_is_safe("INSTALL foo\u{1b}[31m"));
    assert!(!command_is_safe("\rINSTALL foo"));
}

#[test]
fn malformed_batch_fails_without_queuing_valid_commands() {
    let txn = Transaction::without_poll();
    let result = Rc::new(Cell::new(None));
    let result_cb = result.clone();
    txn.run_batch(
        vec!["INSTALL good".into(), "REMOVE bad\nINSTALL other".into()],
        move |ok| result_cb.set(Some(ok)),
    );
    assert_eq!(result.get(), Some(false));
    assert!(txn.inner.batches.borrow().is_empty());
    assert_eq!(txn.inner.state.get(), TxnState::NotRunning);
}

#[test]
fn empty_batch_succeeds_without_starting_helper() {
    let txn = Transaction::without_poll();
    let result = Rc::new(Cell::new(None));
    let result_cb = result.clone();
    txn.run_batch(Vec::new(), move |ok| result_cb.set(Some(ok)));
    assert_eq!(result.get(), Some(true));
    assert_eq!(txn.inner.state.get(), TxnState::NotRunning);
}

#[test]
fn malformed_only_batch_fails() {
    let txn = Transaction::without_poll();
    let result = Rc::new(Cell::new(None));
    let result_cb = result.clone();
    txn.run_batch(vec!["INSTALL bad\nREMOVE other".into()], move |ok| {
        result_cb.set(Some(ok));
    });
    assert_eq!(result.get(), Some(false));
    assert!(txn.inner.batches.borrow().is_empty());
}
