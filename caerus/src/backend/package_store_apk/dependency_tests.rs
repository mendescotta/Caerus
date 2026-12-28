// SPDX-License-Identifier: GPL-3.0-or-later
use super::details::{
    dependencies, installed_reverse_dependencies, reverse_dependencies, transitive_rdeps,
};
use super::worker::run;
use super::*;

const INSTALLED: &str = r#"[
    {"name":"musl","provides":["so:libc.musl-x86_64.so.1=1"]},
    {"name":"oniguruma","depends":["so:libc.musl-x86_64.so.1"],"provides":["so:libonig.so.5=5.4.0"]},
    {"name":"jq","depends":["so:libc.musl-x86_64.so.1","so:libonig.so.5"]},
    {"name":"jq-plugin","depends":["jq>=1.7","/bin/sh","!jq-legacy"]},
    {"name":"busybox","depends":["so:libc.musl-x86_64.so.1"],"provides":["cmd:sh=1.37"]},
    {"name":"dash","provides":["cmd:sh=0.5"]},
    {"name":"script","depends":["cmd:sh"]}
]"#;

#[test]
fn reverse_dependencies_use_names_and_sole_providers() {
    let graph = reverse_dependencies(INSTALLED).unwrap();
    assert_eq!(graph["oniguruma"], vec!["jq"]);
    assert_eq!(graph["jq"], vec!["jq-plugin"]);
    assert_eq!(graph["musl"], vec!["busybox", "jq", "oniguruma"]);
    // Two installed packages provide cmd:sh, so removing either breaks nothing.
    assert!(!graph.contains_key("busybox") && !graph.contains_key("dash"));
    assert!(reverse_dependencies("not json").is_none());
}

#[test]
fn transitive_reverse_dependencies_follow_the_whole_chain() {
    let graph = reverse_dependencies(INSTALLED).unwrap();
    let mut walk = transitive_rdeps(&graph, &["oniguruma".to_owned()]);
    walk.sort();
    assert_eq!(
        walk,
        vec![
            ("jq".to_owned(), "oniguruma".to_owned()),
            ("jq-plugin".to_owned(), "jq".to_owned())
        ]
    );
    // A root is never reported as its own dependent.
    let walk = transitive_rdeps(&graph, &["oniguruma".to_owned(), "jq".to_owned()]);
    assert_eq!(walk, vec![("jq-plugin".to_owned(), "jq".to_owned())]);
}

/// Every dependent we report must be one apk itself lists. apk may list more:
/// dependents through file paths or one of several installed providers.
#[test]
#[ignore = "needs an APK system; run with --ignored"]
fn reverse_dependencies_agree_with_apk_info_on_this_system() {
    let graph = installed_reverse_dependencies().expect("apk query failed");
    let (mut checked, mut apk_only) = (0, 0);
    for (package, dependents) in &graph {
        let listed: HashSet<String> = run(&["info", "--rdepends", package])
            .unwrap()
            .lines()
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .map(|pkgver| {
                let mut parts = pkgver.trim().rsplitn(3, '-');
                parts.nth(2).unwrap_or(pkgver).to_owned()
            })
            .collect();
        for dependent in dependents {
            assert!(
                listed.contains(dependent),
                "{dependent} needs {package} by our graph, apk lists {listed:?}"
            );
        }
        checked += dependents.len();
        apk_only += listed.len().saturating_sub(dependents.len());
    }
    assert!(checked > 0, "no reverse dependencies found");
    eprintln!("{checked} dependents confirmed by apk, {apk_only} listed only by apk");
}

#[test]
fn uninstalled_package_uses_repository_dependencies_after_empty_query() {
    let mut calls = 0;
    let result = dependencies("app", |args| {
        calls += 1;
        if args.contains(&"--installed") {
            Ok("[]".into())
        } else {
            Ok(r#"[{"depends":["so:libc.so","libfoo>=2"]}]"#.into())
        }
    });
    assert_eq!(result, Some(vec!["so:libc.so".into(), "libfoo>=2".into()]));
    assert_eq!(calls, 2);
}

#[test]
fn installed_dependency_free_package_does_not_use_repository_metadata() {
    assert_eq!(
        dependencies("app", |args| {
            assert!(args.contains(&"--installed"));
            Ok("[{}]".into())
        }),
        Some(vec![])
    );
}

#[test]
fn failed_installed_query_falls_back_and_failed_repository_query_is_unavailable() {
    assert_eq!(
        dependencies("app", |args| {
            if args.contains(&"--installed") {
                Err("unavailable".into())
            } else {
                Ok(r#"[{"depends":["libfoo"]}]"#.into())
            }
        }),
        Some(vec!["libfoo".into()])
    );
    assert_eq!(dependencies("app", |_| Err("unavailable".into())), None);
}
