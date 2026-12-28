// SPDX-License-Identifier: GPL-3.0-or-later
use super::catalogue::{load_apps, load_apps_with, merge_apps};
use super::command::{command, flatpak_available, install_command, remove_command, update_command};
use super::parse::{parse_flatpak_list, parse_remote_ls, parse_size};
use super::schedule::LoadScheduler;
use super::*;

#[test]
fn flatpak_command_output_is_parseable() {
    let command = command();
    assert_eq!(command.get_program(), "flatpak");
    let envs: Vec<_> = command.get_envs().collect();
    assert!(envs.contains(&("LC_ALL".as_ref(), Some("C".as_ref()))));
    assert!(envs.contains(&("G_MESSAGES_DEBUG".as_ref(), None)));
}

#[test]
fn scope_change_during_in_flight_load_is_not_dropped() {
    // Reproduces: user toggles to System while the initial User load is
    // still running. Before the fix, `request()` saw `loading` already
    // true and returned without remembering anything, so the scope
    // change was lost: the next (and only) reply was the stale User
    // load, which got applied, and nothing was ever sent for System.
    let mut sched = LoadScheduler::default();
    assert!(sched.request(), "first request should send immediately");
    assert!(
        !sched.request(),
        "a request while loading must not send a second one"
    );

    // The in-flight reply answers the *old* scope (User), which no
    // longer matches the current scope (System) by the time it
    // arrives.
    let action = sched.reply(false);
    assert!(
        !action.apply,
        "a reply for a scope we've since moved away from must not be applied"
    );
    assert!(
        action.resend,
        "the dropped scope-change request must be resent once the in-flight reply lands"
    );
}

#[test]
fn reload_requested_during_in_flight_load_is_resent_after_reply() {
    let mut sched = LoadScheduler::default();
    assert!(sched.request());
    assert!(!sched.request(), "reload while loading must be queued");

    // This reply matches the current scope (no scope change happened,
    // just a reload request arrived mid-flight), but the queued reload
    // still needs to be resent so the reload isn't silently dropped.
    let action = sched.reply(true);
    assert!(action.apply);
    assert!(action.resend);
}

#[test]
fn reply_matching_current_scope_with_no_pending_request_is_applied_and_quiescent() {
    let mut sched = LoadScheduler::default();
    assert!(sched.request());
    let action = sched.reply(true);
    assert!(action.apply);
    assert!(!action.resend, "no request should be in flight anymore");
    assert!(sched.request(), "scheduler must be ready to send again");
}

/// A fake `flatpak` for `load_apps_with`: answers `list` with one
/// installed app, `remotes` with `remotes`, and `remote-ls` for each
/// remote from `listings` (a missing entry fails, like an unreachable
/// remote with no cache).
fn fake_query<'a>(
    remotes: Result<&'a str, &'a str>,
    listings: &'a [(&'a str, &'a str)],
) -> impl Fn(&[&str]) -> Result<String, String> + 'a {
    move |args: &[&str]| match args[0] {
        "list" => Ok("org.example.Installed\tInstalled\t1\tstable\tx86_64\tflathub\t1\n".into()),
        "remotes" => remotes.map(String::from).map_err(String::from),
        "remote-ls" => {
            let remote = *args.last().unwrap();
            listings
                .iter()
                .find(|(name, _)| *name == remote)
                .map(|(_, out)| (*out).to_string())
                .ok_or_else(|| format!("flatpak remote-ls {remote} failed: unreachable"))
        }
        other => panic!("unexpected flatpak subcommand {other}"),
    }
}

#[test]
fn one_unreachable_remote_keeps_installed_apps_and_other_remotes() {
    let listings = [(
        "flathub",
        "org.example.Other\tOther\t1\tstable\tx86_64\t3\n",
    )];
    let catalogue = load_apps_with(
        FlatpakScope::User,
        fake_query(Ok("flathub\nbroken\n"), &listings),
    )
    .expect("a partial failure must not fail the whole load");
    let ids: Vec<_> = catalogue.apps.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, ["org.example.Installed", "org.example.Other"]);
    assert_eq!(catalogue.warnings.len(), 1);
    assert!(
        catalogue.warnings[0].contains("broken"),
        "{:?}",
        catalogue.warnings
    );
}

#[test]
fn failing_remote_listing_still_shows_installed_apps() {
    let catalogue = load_apps_with(FlatpakScope::User, fake_query(Err("no remotes"), &[]))
        .expect("installed apps must still load");
    assert_eq!(catalogue.apps.len(), 1);
    assert!(catalogue.apps[0].installed);
    assert_eq!(catalogue.warnings.len(), 1);
}

#[test]
fn same_id_on_another_remote_or_branch_is_its_own_row() {
    let installed = parse_flatpak_list("org.example.App\tApp\t1\tstable\tx86_64\tflathub\t1\n");
    let mut available = parse_remote_ls("flathub", "org.example.App\tApp\t1\tstable\tx86_64\t1\n");
    available.extend(parse_remote_ls(
        "flathub-beta",
        "org.example.App\tApp\t2\tbeta\tx86_64\t1\n",
    ));
    let apps = merge_apps(installed, available);
    assert_eq!(apps.len(), 2, "{apps:?}");
    assert!(apps.iter().any(|a| a.installed && a.remote == "flathub"));
    assert!(apps
        .iter()
        .any(|a| !a.installed && a.remote == "flathub-beta" && a.branch == "beta"));
}

#[test]
fn commands_carry_the_rows_remote_and_branch() {
    let app = FlatpakApp {
        id: "org.example.App".into(),
        branch: "beta".into(),
        remote: "flathub-beta".into(),
        ..FlatpakApp::default()
    };
    assert_eq!(
        install_command(&app),
        "FLATPAK_INSTALL flathub-beta org.example.App//beta"
    );
    assert_eq!(update_command(&app), "FLATPAK_UPDATE org.example.App//beta");
    assert_eq!(remove_command(&app), "FLATPAK_REMOVE org.example.App//beta");
    let no_branch = FlatpakApp {
        branch: String::new(),
        ..app
    };
    assert_eq!(remove_command(&no_branch), "FLATPAK_REMOVE org.example.App");
}

#[test]
fn formatted_sizes_empty_versions_and_malformed_rows() {
    let apps = parse_flatpak_list(
        "org.example.App\tExample\t\tstable\tx86_64\tflathub\t45.0 MB\ninvalid\n",
    );
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].version, "");
    assert_eq!(apps[0].installed_size, 45_000_000);
    assert_eq!(parse_size("1.5 MiB"), 1_572_864);
    for value in ["", "unknown", "-1 MB", "NaN MB", "1 widgets"] {
        assert_eq!(parse_size(value), 0, "{value}");
    }
}

#[test]
fn installed_apps_win_deduplication() {
    let installed = parse_flatpak_list("org.example.App\tInstalled\t1\tstable\tx86_64\tlocal\t1\n");
    let available = parse_remote_ls(
        "flathub",
        "org.example.App\tAvailable\t2\tstable\tx86_64\t2\norg.example.Other\tOther\t1\tstable\tx86_64\t3\n",
    );
    let apps = merge_apps(installed, available);
    assert_eq!(apps.len(), 2);
    assert_eq!(apps[0].name, "Installed");
    assert!(apps[0].installed);
    assert!(!apps[1].installed);
    let object = FlatpakAppObject::new(apps[0].clone());
    assert_eq!(object.app(), apps[0]);
}

#[test]
fn the_same_app_in_two_architectures_stays_two_rows_with_full_refs() {
    let installed = parse_flatpak_list(
        "org.example.App\tApp\t1\tstable\tx86_64\tflathub\t1\n\
         org.example.App\tApp\t1\tstable\taarch64\tflathub\t1\n",
    );
    let apps = merge_apps(installed, Vec::new());
    assert_eq!(apps.len(), 2);
    let removals: Vec<_> = apps.iter().map(remove_command).collect();
    assert!(removals.contains(&"FLATPAK_REMOVE app/org.example.App/x86_64/stable".to_string()));
    assert!(removals.contains(&"FLATPAK_REMOVE app/org.example.App/aarch64/stable".to_string()));
}

#[test]
fn a_remote_without_a_cached_summary_is_marked_for_refresh() {
    let catalogue = load_apps_with(FlatpakScope::User, |args| match args[0] {
        "remotes" => Ok("flathub\nother\n".into()),
        "remote-ls" if args.last() == Some(&"flathub") => Err(
            "flatpak remote-ls failed: error: Unable to load summary from remote flathub: \
             No cached summary for remote 'flathub'"
                .into(),
        ),
        "remote-ls" => Err("flatpak remote-ls failed: unreachable".into()),
        _ => Ok(String::new()),
    })
    .unwrap();
    assert_eq!(catalogue.uncached, ["flathub"]);
    assert_eq!(catalogue.warnings.len(), 2);
}

#[test]
fn a_configured_remote_with_no_cached_apps_is_still_reported() {
    let catalogue = load_apps_with(FlatpakScope::User, |args| match args[0] {
        "remotes" => Ok("flathub\n".into()),
        _ => Ok(String::new()),
    })
    .unwrap();
    assert!(catalogue.apps.is_empty());
    assert_eq!(catalogue.remotes, ["flathub"]);
}

#[test]
fn parse_flatpak_list_reads_installed_apps() {
    let apps = parse_flatpak_list(
        "org.example.App\tExample App\t1.2.3\tstable\tx86_64\tflathub\t45000000\n",
    );
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].id, "org.example.App");
    assert!(apps[0].installed);
    assert_eq!(apps[0].installed_size, 45000000);
}

#[test]
fn empty_outputs_are_empty() {
    assert!(parse_flatpak_list("").is_empty());
    assert!(parse_remote_ls("flathub", "").is_empty());
}

#[test]
fn parse_remote_ls_marks_apps_not_installed() {
    let apps = parse_remote_ls(
        "flathub",
        "org.example.Other\tOther App\t2.0\tstable\tx86_64\t10000000\n",
    );
    assert_eq!(apps.len(), 1);
    assert!(!apps[0].installed);
    assert_eq!(apps[0].remote, "flathub");
}

/// Loads this machine's real user catalogue through the `flatpak` CLI.
/// Read-only: loading never refreshes AppStream data itself.
#[test]
#[ignore = "runs the real flatpak CLI against the user installation; run with --ignored"]
fn real_user_catalogue_gets_appstream_details() {
    if !flatpak_available() {
        return;
    }
    let (catalogue, _stale) = load_apps(FlatpakScope::User);
    let catalogue = catalogue.unwrap();
    let with_details = catalogue.apps.iter().filter(|a| a.meta.is_some()).count();
    eprintln!("{} apps, {with_details} with details", catalogue.apps.len());
    if !catalogue.apps.is_empty() {
        assert!(
            with_details * 2 > catalogue.apps.len(),
            "most apps get details"
        );
    }
}
