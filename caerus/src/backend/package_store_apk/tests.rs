// SPDX-License-Identifier: GPL-3.0-or-later
use super::details::safe;
use super::inventory::load_with;
use super::inventory::{records, repo_copies, repo_copies_all, repository_url};
use super::preview::{blocked_removals, parse_simulation, plan_records, preview};
use super::version::compare_versions;
use super::*;
use crate::backend::package::RepoCopy;

#[test]
fn reports_removals_apk_keeps_for_dependents() {
    let output = "World updated, but the following packages are not removed due to:\n  musl: build-base rust\n        jq\n  oniguruma: jq\n  git: world\n       cmd:git\n\nOK: 9099 KiB in 18 packages\n";
    assert_eq!(
        blocked_removals(output),
        vec![
            "musl: build-base rust jq",
            "oniguruma: jq",
            "git: world cmd:git"
        ]
    );
    assert!(blocked_removals(
        "(1/2) Purging jq (1.8.2-r0)\n(2/2) Purging oniguruma (6.9.10-r0)\nOK: 8208 KiB in 16 packages\n"
    )
    .is_empty());
}

#[test]
fn apk_version_order() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for (a, b, want) in [
        ("1.0", "1.0", Equal),
        ("1.0-r1", "1.0-r0", Greater),
        ("1.10", "1.9", Greater),
        ("1.0", "1.0.1", Less),
        ("1.0a", "1.0", Greater),
        ("1.0a", "1.0.1", Less),
        ("1.0_rc1", "1.0", Less),
        ("1.0_alpha2", "1.0_beta1", Less),
        ("1.0_p1", "1.0", Greater),
        ("1.0_p1", "1.0-r5", Greater),
        ("26.03-r0", "26.02-r3", Greater),
        ("2.0", "1.99_git20260101", Greater),
    ] {
        assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
        assert_eq!(compare_versions(b, a), want.reverse(), "{b} vs {a}");
    }
}

#[test]
fn leading_zero_components_follow_apk_order_in_package_details() {
    use std::cmp::Ordering::{Equal, Greater, Less};
    for (a, b, want) in [
        ("1.01-r0", "1.1-r0", Less),
        ("1.1-r0", "1.02-r0", Greater),
        ("1.001", "1.01", Less),
        ("1.0", "1.00", Less),
        ("01.1", "1.1", Equal),
        ("1.0-r01", "1.0-r1", Equal),
        ("1.0_rc01", "1.0_rc1", Equal),
    ] {
        assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
        assert_eq!(compare_versions(b, a), want.reverse(), "{b} vs {a}");
    }
    let package = Package {
        name: "app".into(),
        state: PkgState::Upgradable,
        version_installed: Some("1.01-r0".into()),
        version_available: Some("1.1-r0".into()),
        ..Package::default()
    };
    assert!(package.has_newer_available_version());
}

#[test]
fn parses_apk_query_json_fields() {
    let r = records(
        r#"[{"name":"7zip","version":"26.03-r0","description":"File archiver with a high compression ratio","arch":"x86_64","license":"LGPL-2.0-only AND BSD-3-Clause AND custom:unrar","url":"https://7-zip.org","installed-size":2908560,"file-size":1278773,"repositories":["https://repo.chimera-linux.org/current/main"]}]"#,
    )
    .unwrap();
    assert_eq!(r[0].name, "7zip");
    assert_eq!(r[0].installed_size, 2_908_560);
    assert_eq!(
        repository_url(&r[0].repositories).as_deref(),
        Some("https://repo.chimera-linux.org/current/main")
    );
}
#[test]
fn serde_parser_handles_escaped_unicode_and_nested_arrays() {
    let r = records(r#"[{"name":"foo","version":"1-r0","description":"say \"héllo\"","repositories":["lib/apk/db/installed","https://repo.example"],"depends":["so:libc.so"]}]"#).unwrap();
    assert_eq!(r[0].description, "say \"héllo\"");
    assert_eq!(
        repository_url(&r[0].repositories).as_deref(),
        Some("https://repo.example")
    );
}
#[test]
fn repo_copies_skip_the_installed_db_marker() {
    let r = records(r#"[{"name":"foo","version":"2-r0","repositories":["lib/apk/db/installed","https://a.example/main","https://b.example/main"]}]"#).unwrap();
    let copies = repo_copies(&r[0].version, &r[0].repositories);
    assert_eq!(
        copies,
        vec![
            RepoCopy {
                repository: "https://a.example/main".into(),
                version: "2-r0".into()
            },
            RepoCopy {
                repository: "https://b.example/main".into(),
                version: "2-r0".into()
            }
        ]
    );
    assert!(repo_copies("1", &["lib/apk/db/installed".into()]).is_empty());
}
#[test]
fn repo_copies_all_collects_distinct_versions_across_records() {
    let r = records(r#"[{"name":"foo","version":"1-r0","repositories":["https://a.example/main"]},{"name":"foo","version":"2-r0","repositories":["https://b.example/main"]},{"name":"foobar","version":"9-r0","repositories":["https://c.example"]}]"#).unwrap();
    let copies = repo_copies_all("foo", &r);
    assert_eq!(copies.len(), 2);
    assert_eq!(copies[0].version, "1-r0");
    assert_eq!(copies[1].repository, "https://b.example/main");
    assert_eq!(copies[1].version, "2-r0");
}
#[test]
fn package_name_allowlist_rejects_switches() {
    assert!(!safe("--help"));
    assert!(!safe("/tmp/foo.apk"));
    assert!(!safe("foo.apk"));
    assert!(safe("foo+bar"));
}

#[test]
#[ignore = "needs an APK system with `gimp` not installed; run with --ignored"]
fn install_preview_reports_sizes_for_every_package_on_this_system() {
    let started = std::time::Instant::now();
    let preview = preview(&[PreviewOp::Install("gimp".into())]).expect("preview failed");
    let installs: Vec<_> = preview
        .items
        .iter()
        .filter(|item| item.action == crate::backend::transaction_preview::TransAction::Install)
        .collect();
    assert!(installs.len() > 10, "expected many new packages");
    for item in &installs {
        assert!(item.download_size > 0, "{} has no size", item.pkgname);
    }
    eprintln!(
        "previewed {} packages in {:?}",
        preview.items.len(),
        started.elapsed()
    );
}

#[test]
fn preview_sizes_take_two_queries_whatever_the_plan_size() {
    let mut calls = Vec::new();
    let (available, installed) = plan_records(
        |args| {
            calls.push(args.join(" "));
            Ok(if args.contains(&"--installed") {
                r#"[{"name":"app","version":"1-r0","installed-size":10}]"#.into()
            } else {
                assert!(args.starts_with(&["query", "--from", "repositories", "--all-matches"]));
                r#"[{"name":"app","version":"3-r0","file-size":9},{"name":"app","version":"2-r0","file-size":5},{"name":"dep","version":"1-r0"}]"#.into()
            })
        },
        &["app", "dep", "gone"],
    )
    .unwrap();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|call| call.ends_with("json app dep gone")));
    assert_eq!(available.len(), 3);
    let planned = available
        .iter()
        .find(|row| row.name == "app" && row.version == "2-r0")
        .unwrap();
    assert_eq!(planned.file_size, 5);
    assert_eq!(installed["app"].installed_size, 10);
    assert!(!installed.contains_key("dep"));

    let mut called = false;
    let (available, installed) = plan_records(
        |_| {
            called = true;
            Ok("[]".into())
        },
        &[],
    )
    .unwrap();
    assert!(!called && available.is_empty() && installed.is_empty());

    assert!(plan_records(|_| Err("apk failed".into()), &["app"]).is_err());
    assert!(plan_records(|_| Ok("not json".into()), &["app"]).is_err());
}

#[test]
fn a_changing_announced_total_is_refused() {
    let output =
        "(1/3) Installing alpha (1-r0)\n(2/2) Installing beta (1-r0)\nOK: 1 MiB in 2 packages\n";
    assert!(parse_simulation(output).is_none());
}

#[test]
fn plans_of_ten_or_more_rows_with_padded_ordinals_are_read() {
    let output: String = (1..=12)
        .map(|i| format!("({i:>2}/12) Installing pkg{i} (1.{i}-r0)\n"))
        .chain(["OK: 312.5 MiB in 225 packages\n".to_string()])
        .collect();
    assert!(output.starts_with("( 1/12) Installing pkg1 (1.1-r0)"));
    let plan = parse_simulation(&output).unwrap();
    assert_eq!(plan.len(), 12);
    assert_eq!((plan[0].0.as_str(), plan[0].1.as_str()), ("pkg1", "1.1-r0"));
    assert_eq!(
        plan[0].2,
        crate::backend::transaction_preview::TransAction::Install
    );
    assert_eq!(plan[11].0, "pkg12");
    // Padding does not let a row skip or repeat its place in the plan.
    let skipped = output.replace("( 2/12)", "( 3/12)");
    assert!(parse_simulation(&skipped).is_none());
}

/// A plan of `total` installs in apk-tools v3's layout, where the ordinal
/// is padded to the total's width, or v2's, where it is not.
fn numbered_plan(total: usize, padded: bool) -> String {
    let width = if padded { total.to_string().len() } else { 0 };
    (1..=total)
        .map(|i| format!("({i:>width$}/{total}) Installing pkg{i} (1.{i}-r0)\n"))
        .chain(["OK: 312.5 MiB in 225 packages\n".to_string()])
        .collect()
}

#[test]
fn plans_of_every_size_are_read_padded_or_not() {
    for total in [1, 9, 10, 99, 100, 120, 1000] {
        for padded in [true, false] {
            let output = numbered_plan(total, padded);
            let plan = parse_simulation(&output)
                .unwrap_or_else(|| panic!("{total} rows, padded: {padded}"));
            assert_eq!(plan.len(), total);
            assert_eq!(plan[total - 1].0, format!("pkg{total}"));
        }
    }
    assert!(numbered_plan(120, true).starts_with("(  1/120) Installing pkg1"));
    assert!(numbered_plan(120, true).contains("( 99/120) Installing pkg99"));
    // A plan cut short after its padded rows is still refused.
    let output = numbered_plan(120, true);
    let truncated: String = output.lines().take(100).map(|l| format!("{l}\n")).collect();
    assert!(parse_simulation(&truncated).is_none());
}

#[test]
fn replacements_downgrades_and_tagged_packages_are_read() {
    use crate::backend::transaction_preview::TransAction;
    let output = "( 1/10) Installing dep (1.0-r0)\n\
        ( 2/10) Upgrading app (2.0-r0 -> 3.0-r0)\n\
        ( 3/10) Downgrading lib (2.0-r0 -> 1.9-r0)\n\
        ( 4/10) Replacing musl (1.2.5-r0 -> 1.2.5-r0)\n\
        ( 5/10) Reinstalling busybox (1.37.0-r0)\n\
        ( 6/10) Purging old (1.0-r0)\n\
        ( 7/10) Upgrading edge-tool@testing (0.1-r0 -> 0.2-r0)\n\
        ( 8/10) Installing new-tool@community (4.0-r1)\n\
        ( 9/10) Installing py3-foo (1.0-r0)\n\
        (10/10) Installing g++ (14.2.0-r4)\n\
        OK: 312.5 MiB in 225 packages\n";
    let plan = parse_simulation(output).unwrap();
    let rows: Vec<_> = plan
        .iter()
        .map(|(name, version, action)| (name.as_str(), version.as_str(), *action))
        .collect();
    assert_eq!(
        rows,
        [
            ("dep", "1.0-r0", TransAction::Install),
            ("app", "3.0-r0", TransAction::Update),
            ("lib", "1.9-r0", TransAction::Update),
            ("musl", "1.2.5-r0", TransAction::Reinstall),
            ("busybox", "1.37.0-r0", TransAction::Reinstall),
            ("old", "1.0-r0", TransAction::Remove),
            ("edge-tool", "0.2-r0", TransAction::Update),
            ("new-tool", "4.0-r1", TransAction::Install),
            ("py3-foo", "1.0-r0", TransAction::Install),
            ("g++", "14.2.0-r4", TransAction::Install),
        ]
    );
    // Rows the parser cannot price leave the whole plan unconfirmable.
    for row in [
        "(1/1) Updating pinning app@testing (1.0-r0)\n",
        "(1/1) [APK unavailable, skipped] Reinstalling app (1.0-r0)\n",
        "(1/1) Installing app@ (1.0-r0)\n",
        "(1/1) Installing app@a/b (1.0-r0)\n",
    ] {
        assert!(parse_simulation(row).is_none(), "{row}");
    }
}

#[test]
fn parses_all_solver_actions_in_apk_output() {
    let output = "(1/3) Installing dep (1.0-r0)\n(2/3) Upgrading app (2.0-r0 -> 3.0-r0)\n(3/3) Purging old (1.0-r0)\n";
    let plan = parse_simulation(output).unwrap();
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[0].0, "dep");
    assert_eq!(
        plan[1].2,
        crate::backend::transaction_preview::TransAction::Update
    );
    assert_eq!(plan[1].1, "3.0-r0");
    assert_eq!(plan[2].0, "old");
    assert_eq!(
        plan[2].2,
        crate::backend::transaction_preview::TransAction::Remove
    );
}

#[test]
fn repository_versions_and_installed_only_packages_remain_distinct() {
    let packages = load_with(|args| {
        if args.contains(&"--from") {
            assert!(args.windows(2).any(|pair| pair == ["--from", "repositories"]));
            Ok(r#"[{"name":"app","version":"2-r0","repositories":["https://repo.example"]}]"#.into())
        } else if args.contains(&"--installed") {
            Ok(r#"[{"name":"app","version":"1-r0"},{"name":"firefox","version":"3-r0","repositories":["lib/apk/db/installed"]}]"#.into())
        } else {
            assert!(args.contains(&"--upgradable"));
            Ok(r#"[{"name":"app","version":"2-r0"}]"#.into())
        }
    }).unwrap();
    let app = packages.iter().find(|p| p.name == "app").unwrap();
    assert_eq!(app.version_installed.as_deref(), Some("1-r0"));
    assert_eq!(app.version_available.as_deref(), Some("2-r0"));
    assert_eq!(app.state, PkgState::Upgradable);
    let local = packages.iter().find(|p| p.name == "firefox").unwrap();
    assert_eq!(local.version_installed.as_deref(), Some("3-r0"));
    assert_eq!(local.version_available, None);
    assert_eq!(local.repository, None);
    assert_eq!(local.state, PkgState::Installed);
    assert!(crate::ui::catalog::available_apps(&packages)
        .iter()
        .all(|(_, p)| p.name != "firefox"));
}

#[test]
fn handles_tagged_versioned_and_commented_world_constraints() {
    assert_eq!(
        world_names("# comment\nfoo@testing>=1.2\nbar~2\nbaz=3\n"),
        HashSet::from(["foo".into(), "bar".into(), "baz".into()])
    );
}

#[test]
fn review_incomplete_numbered_simulation_is_refused() {
    let output = "(1/2) Installing alpha (1.0-r0)\nOK: 12 MiB in 2 packages\n";
    assert!(parse_simulation(output).is_none());
}
