// SPDX-License-Identifier: GPL-3.0-or-later
#[cfg(feature = "apk")]
use super::scan::merge_apk_repos;
use super::scan::{apk_owned_lines, scan_configured_repos_in};
use super::*;

struct RepoFixture(std::path::PathBuf);

impl RepoFixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "caerus-ui-repos-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_nanos())
        ));
        std::fs::create_dir_all(path.join("etc")).expect("create fixture etc directory");
        std::fs::create_dir_all(path.join("vendor")).expect("create fixture vendor directory");
        Self(path)
    }

    fn etc(&self) -> std::path::PathBuf {
        self.0.join("etc")
    }

    fn vendor(&self) -> std::path::PathBuf {
        self.0.join("vendor")
    }
}

impl Drop for RepoFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn repo_scan_aggregates_enabled_duplicates_and_normalizes_whitespace() {
    let fixture = RepoFixture::new();
    let url = "https://repo.example/current";
    std::fs::write(
        fixture.etc().join("10-first.conf"),
        format!("#repository={url}\n"),
    )
    .expect("write first local fixture");
    std::fs::write(
        fixture.etc().join("90-shadow.conf"),
        format!("repository={url}  \nlocal-setting=keep\n"),
    )
    .expect("write shadowing local fixture");
    std::fs::write(
        fixture.vendor().join("90-shadow.conf"),
        format!("repository={url}\n"),
    )
    .expect("write vendor fixture");

    let repos = scan_configured_repos_in(
        fixture.etc().to_str().expect("fixture path is UTF-8"),
        fixture.vendor().to_str().expect("fixture path is UTF-8"),
    );

    assert_eq!(repos, vec![(url.to_string(), true, true)]);
}

#[test]
fn repo_with_effective_vendor_duplicate_is_not_removable_from_local_copy() {
    let fixture = RepoFixture::new();
    let url = "https://repo.example/current";
    std::fs::write(
        fixture.etc().join("10-local.conf"),
        format!("#repository={url}\n"),
    )
    .expect("write local fixture");
    std::fs::write(
        fixture.vendor().join("20-vendor.conf"),
        format!("repository={url}\n"),
    )
    .expect("write vendor fixture");

    let repos = scan_configured_repos_in(
        fixture.etc().to_str().expect("fixture path is UTF-8"),
        fixture.vendor().to_str().expect("fixture path is UTF-8"),
    );

    assert_eq!(repos, vec![(url.to_string(), false, true)]);
}

#[test]
fn apk_owned_lines_skip_comments_and_blanks() {
    assert_eq!(
        apk_owned_lines("# Managed\n\n  https://a/x  \nhttps://b/y\n"),
        ["https://a/x", "https://b/y"]
    );
}

// `apk query --fields repositories` prints base URLs (database.c, v3.0.0).
#[cfg(feature = "apk")]
#[test]
fn apk_merge_hides_only_an_unambiguous_owned_match() {
    let base = |u: &str| u.to_string();
    let rows = merge_apk_repos(
        [base("https://a/x"), base("https://sys/main")],
        &[base("v2 https://a/x/")],
        &[],
    );
    assert_eq!(
        rows,
        [
            ("https://sys/main".to_string(), false, true),
            ("v2 https://a/x/".to_string(), true, true),
        ]
    );
}

#[cfg(feature = "apk")]
#[test]
fn apk_merge_keeps_a_system_v2_source_next_to_our_v3_at_the_same_url() {
    let base = |u: &str| u.to_string();
    let rows = merge_apk_repos(
        [base("https://h/main")],
        &[base("v3 https://h/main")],
        &[base("https://h/main")],
    );
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.contains(&("https://h/main".to_string(), false, true)));
    assert!(rows.contains(&("v3 https://h/main".to_string(), true, true)));
    // Both formats owned at one base: ambiguous as well.
    let rows = merge_apk_repos(
        [base("https://h/main")],
        &[base("v2 https://h/main"), base("v3 https://h/main")],
        &[],
    );
    assert_eq!(rows.len(), 3, "{rows:?}");
}

#[cfg(feature = "apk")]
#[test]
fn apk_merge_never_hides_a_repository_that_shares_a_prefix() {
    let base = |u: &str| u.to_string();
    let rows = merge_apk_repos(
        [
            base("https://example.org/main-debug"),
            base("https://example.org/main"),
        ],
        &[base("v2 https://example.org/main")],
        &[],
    );
    let urls: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert!(urls.contains(&"https://example.org/main-debug"));
    assert!(urls.contains(&"v2 https://example.org/main"));
    assert!(!urls.contains(&"https://example.org/main"));
}

#[test]
fn fingerprint_parsed_from_helper_log() {
    assert_eq!(
        fingerprint_from_log("LOG Fingerprint: 3D:22:2E:EB:26:A5:15:A8").as_deref(),
        Some("3d:22:2e:eb:26:a5:15:a8")
    );
    assert_eq!(fingerprint_from_log("LOG Fingerprint: nope"), None);
    assert_eq!(fingerprint_from_log("LOG syncing"), None);
}
