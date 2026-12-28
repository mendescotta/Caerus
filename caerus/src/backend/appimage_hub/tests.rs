// SPDX-License-Identifier: GPL-3.0-or-later
use super::assets::{
    belongs_to, candidate_assets, fallback_pattern, fallback_source, name_word, product_assets,
};
use super::feed::{
    fetch_feed, icon_file_name, icon_url, load_cached, load_cached_in, parse_feed, partial_path,
    plain_text, Cached, FEED_FILE, FEED_MAX_AGE,
};
use super::*;
use std::path::Path;
use std::time::Duration;

fn app(name: &str, description: &str, categories: &[&str]) -> HubApp {
    HubApp {
        name: name.into(),
        description: description.into(),
        categories: categories.iter().map(ToString::to_string).collect(),
        author: None,
        license: None,
        icon: None,
        github: ("me".into(), name.into()),
    }
}

#[test]
fn parse_feed_keeps_what_has_a_github_repository() {
    let apps = parse_feed(
        br#"{"items":[
            {"name":"App","description":"An app","categories":["Utility"],"license":null,
             "authors":[{"url":"https://example.com"},{"name":" Ada "},{"name":"Bob"}],
             "icons":["App/icons/a.png"],
             "links":[{"type":"GitHub","url":"me/app"},{"type":"Download","url":"https://example.com/dl"}]},
            {"name":"Plain","links":[{"type":"Download","url":"https://example.com/dl"}]},
            {"name":"Deep","links":[{"type":"GitHub","url":"me/app/extra"}]},
            {"name":"Up","links":[{"type":"GitHub","url":"../x"}]},
            {"description":"no name"}
        ]}"#,
    )
    .unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].github, ("me".into(), "app".into()));
    assert_eq!(apps[0].license, None);
    assert_eq!(apps[0].icon.as_deref(), Some("App/icons/a.png"));
    assert_eq!(apps[0].categories, ["Utility"]);
    // The first author with a name.
    assert_eq!(apps[0].author.as_deref(), Some("Ada"));
}

#[test]
fn each_download_gets_its_own_partial_file() {
    let dest = Path::new("/cache/icons/abc.png");
    let first = partial_path(dest);
    let second = partial_path(dest);
    assert_ne!(first, second);
    assert_eq!(first.parent(), dest.parent());
    assert!(first
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with(".abc.png.part-"));
}

#[test]
fn html_descriptions_become_plain_text() {
    assert_eq!(
        plain_text(
            "<p>Krita is a &quot;studio&quot;.</p>\n<p>It&apos;s <b>fast</b> &amp; free.</p>"
        ),
        "Krita is a \"studio\". It's fast & free."
    );
    assert_eq!(plain_text("<ul><li>One</li><li>Two</li></ul>"), "One Two");
    assert_eq!(
        plain_text("1 &lt; 2 &gt; 0 &#39;x&#39; &unknown; a<b"),
        "1 < 2 > 0 'x' &unknown; a<b"
    );
    assert_eq!(plain_text("  plain   text \n"), "plain text");
    // A multi-byte character near an ampersand must not split a slice.
    assert_eq!(plain_text("R&D — ünïcödé ✓"), "R&D — ünïcödé ✓");
    assert_eq!(plain_text("&—————"), "&—————");
    let apps = parse_feed(
        br#"{"items":[{"name":"A","description":"<p>Hi &amp; bye</p>",
            "links":[{"type":"GitHub","url":"me/a"}]}]}"#,
    )
    .unwrap();
    assert_eq!(apps[0].description, "Hi & bye");
}

#[test]
fn unterminated_tags_stay_literal_text() {
    assert_eq!(plain_text("a <b c &amp; <i d"), "a <b c & <i d");
    assert_eq!(plain_text("<p>x</p> <b y"), "x <b y");
    // Many openings without a `>`: linear, not one scan per opening.
    let long = "<a ".repeat(200_000);
    let start = std::time::Instant::now();
    assert_eq!(plain_text(&long), long.trim_end());
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn feed_strings_lose_interior_nuls() {
    let apps = parse_feed(
        br#"{"items":[
            {"name":"Ap\u0000p","description":"<p>D\u0000esc &#0;</p>",
             "categories":["Util\u0000ity","\u0000"],
             "links":[{"type":"GitHub","url":"m\u0000e/app"}]},
            {"name":"\u0000"}
        ]}"#,
    )
    .unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].name, "App");
    assert_eq!(apps[0].description, "Desc &#0;");
    assert_eq!(apps[0].categories, ["Utility"]);
    assert_eq!(apps[0].github, ("me".into(), "app".into()));
}

#[test]
fn parse_feed_rejects_non_feed_json() {
    assert!(parse_feed(b"[]").is_err());
    assert!(parse_feed(b"{}").is_err());
    assert!(parse_feed(b"not json").is_err());
}

#[test]
fn icon_url_only_for_safe_relative_paths() {
    assert_eq!(
        icon_url("App/icons/a.png").as_deref(),
        Some("https://appimage.github.io/database/App/icons/a.png")
    );
    for bad in ["/etc/x.png", "App/../../x.png", "https://evil/x.png", ""] {
        assert_eq!(icon_url(bad), None, "{bad}");
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "caerus-appimage-hub-{tag}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const ONE_APP_FEED: &[u8] =
    br#"{"items":[{"name":"App","links":[{"type":"GitHub","url":"me/app"}]}]}"#;

#[test]
fn cache_dated_in_the_future_is_stale() {
    let dir = temp_dir("future");
    std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
    let week_ago = std::time::SystemTime::now() - Duration::from_secs(7 * 86_400);
    assert!(matches!(load_cached_in(&dir, week_ago), Cached::Stale(_)));
    let moment_ago = std::time::SystemTime::now() - Duration::from_secs(5);
    assert!(matches!(
        load_cached_in(&dir, moment_ago),
        Cached::Fresh(..)
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cache_younger_than_a_day_is_fresh() {
    let dir = temp_dir("fresh");
    std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
    let now = std::time::SystemTime::now() + Duration::from_secs(3600);
    match load_cached_in(&dir, now) {
        Cached::Fresh(apps, left) => {
            assert_eq!(apps[0].name, "App");
            assert!(left <= FEED_MAX_AGE - Duration::from_secs(3600));
            assert!(left > FEED_MAX_AGE - Duration::from_secs(3700));
        }
        other => panic!("expected Fresh, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cache_older_than_a_day_is_stale_but_still_used() {
    let dir = temp_dir("stale");
    std::fs::write(dir.join(FEED_FILE), ONE_APP_FEED).unwrap();
    let now = std::time::SystemTime::now() + FEED_MAX_AGE + Duration::from_secs(60);
    match load_cached_in(&dir, now) {
        Cached::Stale(apps) => assert_eq!(apps[0].name, "App"),
        other => panic!("expected Stale, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_or_corrupt_cache_is_missing() {
    let dir = temp_dir("missing");
    let now = std::time::SystemTime::now();
    assert!(matches!(load_cached_in(&dir, now), Cached::Missing));
    std::fs::write(dir.join(FEED_FILE), b"{broken").unwrap();
    assert!(matches!(load_cached_in(&dir, now), Cached::Missing));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn icon_cache_names_are_hashes_with_safe_extensions() {
    let png = icon_file_name("App/icons/a.png");
    assert!(png.ends_with(".png"));
    assert_eq!(png.len(), 64 + 4);
    assert!(png[..64]
        .bytes()
        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert_eq!(icon_file_name("App/a.exe").len(), 64);
    assert!(icon_file_name("App/a.SVG").ends_with(".svg"));
    assert_ne!(icon_file_name("A/a.png"), icon_file_name("B/a.png"));
}

/// The download-and-cache path against a local feed: a fake `curl`
/// first on `PATH` writes a fixture to its `-o` file.
#[test]
#[ignore = "mutates PATH and XDG_CACHE_HOME; run with --ignored --test-threads=1"]
fn fetched_feed_is_parsed_and_cached() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp_dir("fixture");
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let curl = bin.join("curl");
    std::fs::write(
        &curl,
        r#"#!/bin/sh
while [ $# -gt 0 ]; do
if [ "$1" = -o ]; then out=$2; fi
shift
done
printf '%s' '{"items":[{"name":"One","links":[{"type":"GitHub","url":"me/one"}]},{"name":"Two"}]}' >"$out"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&curl, std::fs::Permissions::from_mode(0o755)).unwrap();
    let saved_path = std::env::var_os("PATH");
    let saved_cache = std::env::var_os("XDG_CACHE_HOME");
    let paths =
        std::iter::once(bin.clone()).chain(saved_path.iter().flat_map(std::env::split_paths));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    std::env::set_var("XDG_CACHE_HOME", &dir);
    let apps = fetch_feed();
    let cached = load_cached();
    match saved_path {
        Some(value) => std::env::set_var("PATH", value),
        None => std::env::remove_var("PATH"),
    }
    match saved_cache {
        Some(value) => std::env::set_var("XDG_CACHE_HOME", value),
        None => std::env::remove_var("XDG_CACHE_HOME"),
    }
    let apps = apps.unwrap();
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].github, ("me".into(), "one".into()));
    assert!(matches!(cached, Cached::Fresh(ref saved, _) if *saved == apps));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The live catalogue. Needs the network, so the smoke run (every
/// ignored test) skips it unless `CAERUS_NETWORK_TESTS` is set.
#[test]
#[ignore = "downloads the real catalogue when CAERUS_NETWORK_TESTS is set; mutates XDG_CACHE_HOME"]
fn real_feed_loads() {
    if std::env::var_os("CAERUS_NETWORK_TESTS").is_none() {
        return;
    }
    let dir = temp_dir("real");
    let saved = std::env::var_os("XDG_CACHE_HOME");
    std::env::set_var("XDG_CACHE_HOME", &dir);
    let apps = fetch_feed();
    match saved {
        Some(value) => std::env::set_var("XDG_CACHE_HOME", value),
        None => std::env::remove_var("XDG_CACHE_HOME"),
    }
    let apps = apps.unwrap();
    assert!(apps.len() > 1000, "{}", apps.len());
    assert!(dir.join("caerus").join(FEED_FILE).is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

fn asset(name: &str) -> ReleaseAsset {
    ReleaseAsset {
        name: name.into(),
        release: crate::backend::appimage_update::Release {
            tag: "v1".into(),
            download_url: format!("https://example.com/{name}"),
            revision: String::new(),
            sha256: None,
            size: None,
        },
    }
}

fn names<'a>(assets: &[&'a ReleaseAsset]) -> Vec<&'a str> {
    assets.iter().map(|a| a.name.as_str()).collect()
}

#[test]
fn candidates_keep_this_arch_and_unmarked_appimages() {
    let assets: Vec<_> = [
        "A-x86_64.AppImage",
        "A-amd64.appimage",
        "A-aarch64.AppImage",
        "A.AppImage",
        "A.AppImage.zsync",
        "A-x86_64.tar.gz",
    ]
    .map(asset)
    .into();
    assert_eq!(
        names(&candidate_assets(&assets, "x86_64")),
        ["A-x86_64.AppImage", "A-amd64.appimage", "A.AppImage"]
    );
    assert_eq!(
        names(&candidate_assets(&assets, "aarch64")),
        ["A-aarch64.AppImage", "A.AppImage"]
    );
    // `x64` is a word of its own, not a part of `x86_64`.
    let x64: Vec<_> = ["A-x64.AppImage", "A-ARM64.AppImage"].map(asset).into();
    assert_eq!(names(&candidate_assets(&x64, "x86_64")), ["A-x64.AppImage"]);
    assert_eq!(
        names(&candidate_assets(&x64, "aarch64")),
        ["A-ARM64.AppImage"]
    );
}

#[test]
fn only_other_arch_assets_leave_no_candidates() {
    let assets = vec![asset("A-aarch64.AppImage")];
    assert!(candidate_assets(&assets, "x86_64").is_empty());
}

#[test]
fn fallback_pattern_replaces_the_tag_version() {
    use crate::backend::appimage_update_source::glob_matches;
    assert_eq!(
        fallback_pattern("App-1.2.3-x86_64.AppImage", "v1.2.3"),
        "App-*-x86_64.AppImage"
    );
    let twice = fallback_pattern("App-1.2.3-1.2.3.AppImage", "1.2.3");
    assert_eq!(twice, "App-*-*.AppImage");
    assert!(glob_matches(&twice, "App-1.2.3-1.2.3.AppImage"));
    assert_eq!(
        fallback_pattern("App.AppImage", "continuous"),
        "App.AppImage"
    );
    assert_eq!(fallback_pattern("App-1.AppImage", ""), "App-1.AppImage");
    // A short version only replaces whole words, never digits inside one.
    assert_eq!(
        fallback_pattern("App-6-x86_64.AppImage", "v6"),
        "App-*-x86_64.AppImage"
    );
}

#[test]
fn fallback_pattern_replaces_a_v_prefixed_version() {
    assert_eq!(
        fallback_pattern("App-v1.2.3-x86_64.AppImage", "v1.2.3"),
        "App-v*-x86_64.AppImage"
    );
    assert_eq!(fallback_pattern("v1.2.3.AppImage", "1.2.3"), "v*.AppImage");
    // A `v` that ends a longer word is not a version prefix.
    assert_eq!(
        fallback_pattern("Appv1.2.3.AppImage", "1.2.3"),
        "Appv1.2.3.AppImage"
    );
}

#[test]
fn fallback_source_keeps_a_pattern_only_when_it_picks_this_asset() {
    // A sibling for the same machine that the pattern also matches: the
    // update check tells them apart by shape, so the pattern stays.
    let source = fallback_source(
        "me",
        "app",
        "App-1.2.3.AppImage",
        "v1.2.3",
        &["App-1.2.3.AppImage", "App-1.2.3-debug.AppImage"],
        "x86_64",
    );
    assert_eq!(source, "github:me/app@latest:App-*.AppImage");
    // A tag whose version is not in the asset name leaves the exact name.
    let source = fallback_source(
        "me",
        "app",
        "App-20240105.AppImage",
        "release-2024-01",
        &["App-20240105.AppImage"],
        "x86_64",
    );
    assert_eq!(source, "github:me/app@latest:App-20240105.AppImage");
    let source = fallback_source(
        "me",
        "app",
        "App-1.2.3-x86_64.AppImage",
        "v1.2.3",
        &["App-1.2.3-x86_64.AppImage", "App-1.2.3-aarch64.AppImage"],
        "x86_64",
    );
    assert_eq!(source, "github:me/app@latest:App-*-x86_64.AppImage");
}

#[test]
fn other_arch_siblings_do_not_make_an_unmarked_pattern_ambiguous() {
    // electron-builder: x64 has no arch word, arm64 does. Update checks
    // drop the arm64 asset on x86_64, so the wildcard stays usable.
    let assets = [
        "App-1.2.3.AppImage",
        "App-1.2.3-arm64.AppImage",
        "App-1.2.3.tar.gz",
    ];
    let source = fallback_source(
        "me",
        "app",
        "App-1.2.3.AppImage",
        "v1.2.3",
        &assets,
        "x86_64",
    );
    assert_eq!(source, "github:me/app@latest:App-*.AppImage");
    // On arm64 the unmarked asset is not dropped: keep the exact name.
    let source = fallback_source(
        "me",
        "app",
        "App-1.2.3-arm64.AppImage",
        "v1.2.3",
        &assets,
        "aarch64",
    );
    assert_eq!(source, "github:me/app@latest:App-*-arm64.AppImage");
}

#[test]
fn fallback_source_is_a_github_source() {
    use crate::backend::appimage_update_source::{parse_update_source, UpdateSource};
    assert_eq!(
        parse_update_source(&fallback_source(
            "me",
            "app",
            "App-1.0.AppImage",
            "1.0",
            &["App-1.0.AppImage"],
            "x86_64",
        )),
        UpdateSource::GitHub {
            owner: "me".into(),
            repo: "app".into(),
            tag: "latest".into(),
            asset_glob: "App-*.AppImage".into(),
        }
    );
}

#[test]
fn installed_matches_repo_case_insensitively() {
    let integrated = vec![AppImageApp {
        update_source: "github:Me/App@latest:x".into(),
        ..Default::default()
    }];
    let hub = HubApp {
        github: ("me".into(), "app".into()),
        ..app("App", "", &[])
    };
    assert!(installed_app(&hub, &["App"], &integrated).is_some());
    let other = HubApp {
        github: ("me".into(), "other".into()),
        ..app("Other", "", &[])
    };
    assert!(installed_app(&other, &["Other"], &integrated).is_none());
}

#[test]
fn products_sharing_a_repository_keep_their_own_files() {
    let products = ["Converter432Hz", "Player432Hz-3.0", "YangDownloader"];
    let file = "Converter432Hz-3.1-x64.AppImage";
    assert!(belongs_to(file, "Converter432Hz", &products));
    assert!(!belongs_to(file, "Player432Hz-3.0", &products));
    // The longest name wins: Firefox ESR's file is not Firefox's.
    let firefox = ["Firefox", "Firefox_ESR"];
    assert!(belongs_to(
        "firefox-esr-115.AppImage",
        "Firefox_ESR",
        &firefox
    ));
    assert!(!belongs_to("firefox-esr-115.AppImage", "Firefox", &firefox));
    assert!(belongs_to("firefox-120.AppImage", "Firefox", &firefox));
    // Naming no product, or one product per repository: everyone's.
    assert!(belongs_to("app-x86_64.AppImage", "Firefox", &firefox));
    assert!(belongs_to("Other-1.AppImage", "App", &["App"]));
    // The same product listed twice under different spellings.
    assert!(belongs_to("cric-1.AppImage", "CRIC", &["CRIC", "cric"]));

    let assets: Vec<ReleaseAsset> = [
        "Converter432Hz-3.1-x64.AppImage",
        "Player432Hz-3.1-x64.AppImage",
    ]
    .into_iter()
    .map(asset)
    .collect();
    let all: Vec<&ReleaseAsset> = assets.iter().collect();
    assert_eq!(
        names(&product_assets(&all, "Player432Hz-3.0", &products)),
        ["Player432Hz-3.1-x64.AppImage"]
    );
    // The hub's versioned entry names its files without the version.
    assert!(belongs_to(
        "Player432Hz-3.1-x64.AppImage",
        "Player432Hz-3.0",
        &products
    ));
    assert!(!belongs_to(
        "Player432Hz-*-x64.AppImage",
        "Converter432Hz",
        &products
    ));
    assert_eq!(name_word("python3"), "python3");
    assert_eq!(name_word("Player432Hz-3.0"), "player432hz");
    assert_eq!(name_word("-3.0"), "30");
    // A product none of whose files carry its name sees them all.
    assert_eq!(product_assets(&all, "YangDownloader", &products).len(), 2);

    let integrated = vec![AppImageApp {
        update_source: "github:me/apps@latest:Converter432Hz-*-x64.AppImage".into(),
        ..Default::default()
    }];
    let hub = |name: &str| HubApp {
        github: ("me".into(), "apps".into()),
        ..app(name, "", &[])
    };
    assert!(installed_app(&hub("Converter432Hz"), &products, &integrated).is_some());
    assert!(installed_app(&hub("Player432Hz-3.0"), &products, &integrated).is_none());
}

#[test]
#[ignore = "mutates HOME/XDG_DATA_HOME/XDG_CACHE_HOME; run with --ignored --test-threads=1"]
fn prepare_install_downloads_then_asks_before_running_the_appimage() {
    use std::os::unix::fs::PermissionsExt;
    let root = temp_dir("install");
    let saved: Vec<_> = ["HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"]
        .into_iter()
        .map(|key| (key, std::env::var_os(key)))
        .collect();
    std::env::set_var("HOME", root.join("home"));
    std::env::set_var("XDG_DATA_HOME", root.join("home/.local/share"));
    std::env::set_var("XDG_CACHE_HOME", root.join("home/.cache"));
    // Runs only through its extraction runtime, so it needs consent.
    let fixture = root.join("served/App-1.0-x86_64.AppImage");
    std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    std::fs::write(
        &fixture,
        "#!/bin/sh\ncase \"$1\" in\n  --appimage-extract)\n    mkdir -p squashfs-root\n    printf '[Desktop Entry]\\nType=Application\\nName=Hub App\\nExec=AppRun\\n' > squashfs-root/app.desktop\n    ;;\n  *) exit 1 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut served = asset("App-1.0-x86_64.AppImage");
    served.release.tag = "v1.0".into();
    served.release.revision = "9@t".into();
    served.release.download_url = format!("file://{}", fixture.display());
    let hub = HubApp {
        github: ("me".into(), "app".into()),
        ..app("Hub App", "", &[])
    };

    let stages = std::cell::RefCell::new(Vec::new());
    let names = [served.name.as_str()];
    let prepared = prepare_install(&hub, &served, &names, &|p| stages.borrow_mut().push(p));
    let result = match prepared {
        Ok(PreparedInstall::NeedsRuntimeConsent(staged)) => {
            assert!(staged.detail().contains("Hub App"));
            assert!(staged.detail().contains("no published SHA-256 digest"));
            staged.install_with_runtime_consent()
        }
        Ok(PreparedInstall::Installed(_)) => Err("installed without consent".into()),
        Err(e) => Err(e),
    };
    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let installed = result.unwrap();
    assert_eq!(installed.name, "Hub App");
    assert_eq!(
        installed.update_source,
        "github:me/app@latest:App-*-x86_64.AppImage"
    );
    assert_eq!(installed.version, "v1.0");
    assert_eq!(installed.revision, "9@t");
    // Named after the release asset, not after the scratch download.
    assert!(installed
        .appimage_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("app-1-0-x86-64"));
    assert!(stages
        .borrow()
        .contains(&crate::backend::appimage_update::UpdateProgress::AwaitingRuntimeConsent));
    let _ = std::fs::remove_dir_all(&root);
}
