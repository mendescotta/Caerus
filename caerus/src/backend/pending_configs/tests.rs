// SPDX-License-Identifier: GPL-3.0-or-later
use super::diff::{classify_line, diff_pending, unified_diff, Diff, LineKind, MAX_DIFF_BYTES};
use super::scan::{scan, try_scan, walk_entries, MAX_ENTRIES};
use super::*;
use std::os::unix::fs::PermissionsExt;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "caerus-pending-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(root.join("etc")).unwrap();
        Self(root)
    }
    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn an_etc_that_cannot_be_listed_is_an_error_not_an_empty_result() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fixture::new();
    let _ = fs::remove_dir_all(fx.0.join("etc"));
    let err = try_scan(&fx.0, Backend::Xbps).unwrap_err();
    assert!(err.contains("Cannot read"), "{err}");
    fx.write("etc/hosts", b"a\n");
    assert_eq!(try_scan(&fx.0, Backend::Xbps).unwrap().len(), 0);
    // Listing denied (not meaningful for root, which ignores modes).
    fs::set_permissions(fx.0.join("etc"), fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(fx.0.join("etc")).is_err() {
        assert!(try_scan(&fx.0, Backend::Xbps).is_err());
    }
    fs::set_permissions(fx.0.join("etc"), fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn the_root_listing_error_is_propagated_and_child_errors_are_skipped() {
    let fx = Fixture::new();
    // The one listing the scan uses fails: the error comes from it.
    let (mut found, mut budget, mut chain) = (Vec::new(), MAX_ENTRIES, Vec::new());
    let missing = fx.0.join("etc/missing");
    let err = walk_entries(
        &missing,
        Backend::Xbps,
        1,
        &mut budget,
        &mut found,
        &mut chain,
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    // An unlistable child directory is skipped; siblings still found.
    fx.write("etc/a.conf.new-1.0_1", b"x\n");
    fs::create_dir_all(fx.0.join("etc/locked")).unwrap();
    fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let result = try_scan(&fx.0, Backend::Xbps);
    fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(result.unwrap().len(), 1);
}

#[test]
fn xbps_scan_reports_pending_files_with_and_without_a_base() {
    let fx = Fixture::new();
    fx.write("etc/hosts", b"a\n");
    fx.write("etc/hosts.new-0.146_4", b"b\n");
    fx.write("etc/ssh/sshd_config.new-9.8_1", b"c\n");
    fx.write("etc/not-pending.new-latest", b"x");
    fx.write("etc/other.apk-new", b"x");
    let found = scan(&fx.0, Backend::Xbps);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].base, fx.0.join("etc/hosts"));
    assert_eq!(found[0].version.as_deref(), Some("0.146_4"));
    assert_eq!(found[0].new_info.size, 2);
    assert!(found[0].new_info.readable);
    assert!(found[0].base_info().is_some_and(|i| i.size == 2));
    assert_eq!(found[1].base, fx.0.join("etc/ssh/sshd_config"));
    assert_eq!(found[1].base_state, BaseState::Missing);
    assert!(found[1].base_identity.is_none());
}

#[test]
fn apk_scan_uses_the_apk_suffix() {
    let fx = Fixture::new();
    fx.write("etc/fstab", b"a\n");
    fx.write("etc/fstab.apk-new", b"b\n");
    fx.write("etc/hosts.new-1_1", b"x");
    let found = scan(&fx.0, Backend::Apk);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].version, None);
}

#[test]
fn scan_skips_symlinks_unreadable_directories_and_deep_trees() {
    let fx = Fixture::new();
    let real = fx.write("outside/real.conf.new-1_1", b"x");
    std::os::unix::fs::symlink(&real, fx.0.join("etc/link.new-1_1")).unwrap();
    std::os::unix::fs::symlink(fx.0.join("outside"), fx.0.join("etc/linkdir")).unwrap();
    fx.write("etc/locked/a.new-1_1", b"x");
    fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o000)).unwrap();
    fx.write("etc/1/2/3/4/5/6/deep.new-1_1", b"x");
    let found = scan(&fx.0, Backend::Xbps);
    fs::set_permissions(fx.0.join("etc/locked"), fs::Permissions::from_mode(0o755)).unwrap();
    // Running as root would read the locked directory, which is fine too.
    assert!(found.iter().all(|p| !p.new_path.ends_with("link.new-1_1")));
    assert!(found.iter().all(|p| !p.new_path.ends_with("deep.new-1_1")));
    assert!(found
        .iter()
        .all(|p| !p.new_path.starts_with(fx.0.join("etc/linkdir"))));
}

#[test]
fn unreadable_files_report_a_message_instead_of_failing() {
    let fx = Fixture::new();
    let base = fx.write("etc/shadow", b"a\n");
    let new = fx.write("etc/shadow.new-1_1", b"b\n");
    fs::set_permissions(&new, fs::Permissions::from_mode(0o000)).unwrap();
    let found = scan(&fx.0, Backend::Xbps);
    assert_eq!(found[0].base, base);
    if fs::File::open(&new).is_ok() {
        return; // root ignores modes
    }
    assert!(!found[0].new_info.readable);
    match diff_pending(&found[0]) {
        Diff::Unreadable(message) => assert!(message.contains("cannot read"), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(diff_pending(&found[0])
        .notice()
        .is_some_and(|m| m.contains("as your user")));
}

#[test]
fn diff_pending_handles_text_binary_identical_and_missing_base() {
    let fx = Fixture::new();
    fx.write("etc/a", b"one\ntwo\n");
    fx.write("etc/a.new-1_1", b"one\n2\n");
    fx.write("etc/b", b"\0\x01");
    fx.write("etc/b.new-1_1", b"\0\x02");
    fx.write("etc/c", b"same\n");
    fx.write("etc/c.new-1_1", b"same\n");
    fx.write("etc/d.new-1_1", b"fresh\n");
    let found = scan(&fx.0, Backend::Xbps);
    assert!(matches!(diff_pending(&found[0]), Diff::Text(t) if t.contains("-two\n+2\n")));
    assert_eq!(diff_pending(&found[1]), Diff::Binary);
    assert_eq!(diff_pending(&found[2]), Diff::Identical);
    assert!(matches!(diff_pending(&found[3]),
        Diff::Text(t) if t.contains("@@ -0,0 +1 @@\n+fresh\n")));
}

#[test]
fn a_symlinked_or_special_base_is_reported_as_unsupported() {
    let fx = Fixture::new();
    fx.write("etc/real", b"x\n");
    std::os::unix::fs::symlink("real", fx.0.join("etc/hosts")).unwrap();
    fx.write("etc/hosts.new-1_1", b"y\n");
    fs::create_dir(fx.0.join("etc/dir")).unwrap();
    fx.write("etc/dir.new-1_1", b"y\n");
    fx.write("etc/gone.new-1_1", b"y\n");
    let found = scan(&fx.0, Backend::Xbps);
    let by = |name: &str| found.iter().find(|p| p.new_path.ends_with(name)).unwrap();
    for name in ["hosts.new-1_1", "dir.new-1_1"] {
        let entry = by(name);
        assert!(
            matches!(entry.base_state, BaseState::Unsupported(_)),
            "{name}"
        );
        assert!(entry.base_identity.is_none());
        assert!(!entry.actionable());
        assert!(
            matches!(diff_pending(entry), Diff::Unsupported(_)),
            "{name}"
        );
    }
    assert!(matches!(&by("hosts.new-1_1").base_state,
        BaseState::Unsupported(what) if what.contains("symbolic link")));
    let missing = by("gone.new-1_1");
    assert_eq!(missing.base_state, BaseState::Missing);
}

#[test]
fn an_unreadable_base_is_distinct_from_a_missing_one() {
    let fx = Fixture::new();
    let base = fx.write("etc/secret", b"x\n");
    fx.write("etc/secret.new-1_1", b"y\n");
    fs::set_permissions(&base, fs::Permissions::from_mode(0o000)).unwrap();
    let found = scan(&fx.0, Backend::Xbps);
    if fs::File::open(&base).is_ok() {
        return; // root ignores modes
    }
    assert!(matches!(&found[0].base_state, BaseState::Regular(i) if !i.readable));
    assert!(matches!(diff_pending(&found[0]),
        Diff::Unreadable(m) if m.contains("as your user")));
}

#[test]
fn files_swapped_after_the_scan_are_not_followed_or_trusted() {
    let fx = Fixture::new();
    fx.write("etc/a", b"one\n");
    fx.write("etc/a.new-1_1", b"two\n");
    let found = scan(&fx.0, Backend::Xbps);
    let entry = &found[0];
    assert!(matches!(diff_pending(entry), Diff::Text(_)));

    // Replaced by a symlink to a secret.
    let secret = fx.write("secret", b"top secret\n");
    fs::remove_file(&entry.new_path).unwrap();
    std::os::unix::fs::symlink(&secret, &entry.new_path).unwrap();
    match diff_pending(entry) {
        Diff::Unreadable(m) => assert!(m.contains("symbolic link"), "{m}"),
        other => panic!("{other:?}"),
    }

    // Replaced by a FIFO: must neither block nor read.
    fs::remove_file(&entry.new_path).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&entry.new_path)
        .status();
    if made.is_ok_and(|s| s.success()) {
        assert!(matches!(diff_pending(entry), Diff::Unreadable(_)));
    }

    // Replaced by another regular file.
    let _ = fs::remove_file(&entry.new_path);
    fx.write("etc/a.new-1_1", b"different\n");
    assert_eq!(diff_pending(entry), Diff::Changed);
    // The base changed.
    fx.write("etc/a.new-1_1", b"two\n");
    let found = scan(&fx.0, Backend::Xbps);
    fx.write("etc/a", b"edited\n");
    assert_eq!(diff_pending(&found[0]), Diff::Changed);
    // A base that appeared after the scan.
    fx.write("etc/b.new-1_1", b"x\n");
    let found = scan(&fx.0, Backend::Xbps);
    fx.write("etc/b", b"appeared\n");
    let entry = found.iter().find(|p| p.base.ends_with("b")).unwrap();
    assert_eq!(diff_pending(entry), Diff::Changed);
}

#[test]
fn a_parent_directory_swapped_for_a_symlink_is_not_followed() {
    let fx = Fixture::new();
    fx.write("etc/sub/a", b"one\n");
    fx.write("etc/sub/a.new-1_1", b"two\n");
    let found = scan(&fx.0, Backend::Xbps);
    assert_eq!(found.len(), 1);
    assert!(matches!(diff_pending(&found[0]), Diff::Text(_)));
    // Same names and contents elsewhere, reached through a symlink.
    fx.write("elsewhere/a", b"one\n");
    fx.write("elsewhere/a.new-1_1", b"two\n");
    fs::rename(fx.0.join("etc/sub"), fx.0.join("etc/sub.orig")).unwrap();
    std::os::unix::fs::symlink(fx.0.join("elsewhere"), fx.0.join("etc/sub")).unwrap();
    assert_eq!(diff_pending(&found[0]), Diff::Changed);
    // A fresh scan neither follows the link nor reports through it.
    assert!(scan(&fx.0, Backend::Xbps)
        .iter()
        .all(|p| !p.new_path.starts_with(fx.0.join("etc/sub/"))));
    // A directory replaced by another real directory is a different one.
    fs::remove_file(fx.0.join("etc/sub")).unwrap();
    fs::rename(fx.0.join("etc/sub.orig"), fx.0.join("etc/sub")).unwrap();
    assert!(matches!(diff_pending(&found[0]), Diff::Text(_)));
    fs::rename(fx.0.join("etc/sub"), fx.0.join("etc/moved")).unwrap();
    fx.write("etc/sub/a", b"one\n");
    fx.write("etc/sub/a.new-1_1", b"two\n");
    assert_eq!(diff_pending(&found[0]), Diff::Changed);
}

#[test]
fn large_files_are_not_diffed() {
    let fx = Fixture::new();
    fx.write("etc/big", &vec![b'a'; MAX_DIFF_BYTES as usize + 1]);
    fx.write("etc/big.new-1_1", b"x\n");
    let found = scan(&fx.0, Backend::Xbps);
    assert_eq!(diff_pending(&found[0]), Diff::TooLarge);
}

#[test]
fn diff_of_equal_text_is_empty() {
    assert_eq!(unified_diff("a", "b", "x\ny\n", "x\ny\n"), "");
}

#[test]
fn diff_shows_changes_with_context() {
    let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
    let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n10\n";
    assert_eq!(
        unified_diff("old", "new", old, new),
        "--- old\n+++ new\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n"
    );
}

#[test]
fn distant_changes_make_separate_hunks() {
    let old: String = (1..=30).map(|n| format!("{n}\n")).collect();
    let new = old.replacen("2\n", "two\n", 1).replacen("29\n", "x\n", 1);
    let diff = unified_diff("a", "b", &old, &new);
    assert_eq!(diff.matches("@@ -").count(), 2, "{diff}");
    assert!(diff.contains("@@ -1,5 +1,5 @@"));
    assert!(diff.contains("@@ -26,5 +26,5 @@"));
}

#[test]
fn insertions_and_deletions_are_found() {
    assert_eq!(
        unified_diff("a", "b", "a\nc\n", "a\nb\nc\n"),
        "--- a\n+++ b\n@@ -1,2 +1,3 @@\n a\n+b\n c\n"
    );
    assert_eq!(
        unified_diff("a", "b", "a\nb\nc\n", "a\nc\n"),
        "--- a\n+++ b\n@@ -1,3 +1,2 @@\n a\n-b\n c\n"
    );
    assert_eq!(
        unified_diff("a", "b", "", "x\n"),
        "--- a\n+++ b\n@@ -0,0 +1 @@\n+x\n"
    );
}

#[test]
fn a_missing_final_newline_is_a_difference() {
    assert_eq!(
        unified_diff("a", "b", "x\n", "x"),
        "--- a\n+++ b\n@@ -1 +1 @@\n-x\n+x\n\\ No newline at end of file\n"
    );
}

#[test]
fn the_diff_picks_a_longest_common_subsequence() {
    let old = "a\nb\nc\nd\ne\n";
    let new = "b\nc\nx\ne\nf\n";
    let diff = unified_diff("o", "n", old, new);
    let removed = diff
        .lines()
        .filter(|l| l.starts_with('-') && !l.starts_with("---"));
    let added = diff
        .lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"));
    assert_eq!(removed.count(), 2, "{diff}");
    assert_eq!(added.count(), 2, "{diff}");
}

#[test]
fn oversized_middles_fall_back_to_a_full_replacement() {
    let a: Vec<String> = (0..2500).map(|n| format!("a{n}\n")).collect();
    let b: Vec<String> = (0..2500).map(|n| format!("b{n}\n")).collect();
    let (a, b) = (a.concat(), b.concat());
    let diff = unified_diff("a", "b", &a, &b);
    assert_eq!(diff.lines().filter(|l| l.starts_with('-')).count(), 2501);
}

#[test]
fn lines_are_classified_for_display() {
    assert_eq!(classify_line("--- /etc/a"), LineKind::Header);
    assert_eq!(classify_line("+++ /etc/a.new-1_1"), LineKind::Header);
    assert_eq!(classify_line("@@ -1 +1 @@"), LineKind::Hunk);
    assert_eq!(classify_line("+added"), LineKind::Added);
    assert_eq!(classify_line("-removed"), LineKind::Removed);
    assert_eq!(classify_line("--removed dash"), LineKind::Removed);
    assert_eq!(classify_line(" same"), LineKind::Context);
}

#[test]
fn helper_path_requires_the_helper_form() {
    let ok = PendingConfig {
        parents: Vec::new(),
        base: "/etc/hosts".into(),
        base_state: BaseState::Missing,
        base_identity: None,
        new_identity: Identity {
            device: 1,
            inode: 1,
            size: 0,
            modified_ns: 0,
            changed_ns: 0,
        },
        new_path: "/etc/hosts.new-1_1".into(),
        new_info: FileInfo {
            size: 0,
            modified: None,
            readable: true,
        },
        version: Some("1_1".into()),
    };
    // The suffix is XBPS-style, so only an XBPS build offers it to the helper.
    assert_eq!(ok.helper_path().is_some(), BACKEND == Backend::Xbps);
}
