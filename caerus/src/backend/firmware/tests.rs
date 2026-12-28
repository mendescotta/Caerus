// SPDX-License-Identifier: GPL-3.0-or-later
use super::command::{
    clean_log_line, describe_exit, find_fwupdmgr, install_args, refresh_args, tail_lines,
    LineSplitter, MAX_LINE,
};
use super::device::{device_flags, problem_reasons, update_state, FwDevice, PROBLEMS};
use super::install::{
    affected_by, battery_too_low, composite_fde_sibling, composite_siblings, consent_complete,
    install_affects_fde, install_block, revalidate_install, same_cabinet, verify_install, Approved,
    FwAffected, InstallBlock, InstallOutcome,
};
use super::metadata::{
    advanced_remotes, metadata_age, refresh_outcome, refresh_plan, MetadataAge, RefreshKind,
    RefreshPlan, STALE_AFTER_SECS,
};
use super::parse::{
    daemon_props, parse_checksums, parse_device, parse_devices, parse_release, parse_releases,
    parse_remotes,
};
use super::service::{
    fwupd_listed, is_no_upgrades_error, is_nothing_to_do, owner_transition, probe_result,
    ServiceEvent,
};
use super::version::{version_match, VersionMatch};
use super::*;
use glib::prelude::ToVariant;

fn dict(entries: &[(&str, glib::Variant)]) -> glib::Variant {
    let dict = glib::VariantDict::new(None);
    for (key, value) in entries {
        dict.insert_value(key, value);
    }
    dict.end()
}

fn list(dicts: &[glib::Variant]) -> glib::Variant {
    let list =
        glib::Variant::array_from_iter_with_type(glib::VariantTy::VARDICT, dicts.iter().cloned());
    glib::Variant::tuple_from_iter([list])
}

#[test]
fn parses_a_device() {
    let device = parse_device(&dict(&[
        ("DeviceId", "abc123".to_variant()),
        ("Name", "ThinkPad BIOS".to_variant()),
        ("Vendor", "Lenovo".to_variant()),
        ("Version", "1.2.3".to_variant()),
        ("Summary", "System firmware".to_variant()),
        ("Flags", ((1u64 << 1) | (1 << 3)).to_variant()),
        ("Guid", vec!["a".to_string()].to_variant()),
    ]))
    .unwrap();
    assert_eq!(device.id, "abc123");
    assert_eq!(device.vendor, "Lenovo");
    assert!(device.is_updatable());
    assert_eq!(device.flag_labels(), ["Updatable", "Requires AC power"]);
}

#[test]
fn device_parsing_is_tolerant() {
    // No id: dropped. Wrong types: skipped. Missing name: placeholder.
    assert!(parse_device(&dict(&[("Name", "x".to_variant())])).is_none());
    assert!(parse_device(&dict(&[("DeviceId", 5u32.to_variant())])).is_none());
    assert!(parse_device(&"not a dict".to_variant()).is_none());
    let device = parse_device(&dict(&[
        ("DeviceId", "id".to_variant()),
        ("Name", true.to_variant()),
        ("Version", 7u32.to_variant()),
        ("Flags", "many".to_variant()),
    ]))
    .unwrap();
    assert_eq!(device.name, "Unknown device");
    assert_eq!(device.version, "");
    assert_eq!(device.flags, 0);
    assert!(!device.is_updatable());
}

#[test]
fn flags_accept_other_integer_widths() {
    let device = |flags: glib::Variant| {
        parse_device(&dict(&[("DeviceId", "i".to_variant()), ("Flags", flags)])).unwrap()
    };
    assert!(device(2u32.to_variant()).is_updatable());
    assert!(device(2i64.to_variant()).is_updatable());
    assert!(!device((-1i64).to_variant()).is_updatable());
    assert!(device((1u64 << 37).to_variant()).is_updatable());
}

#[test]
fn parses_device_lists_skipping_bad_entries() {
    let reply = list(&[
        dict(&[("DeviceId", "a".to_variant())]),
        dict(&[("Name", "no id".to_variant())]),
        dict(&[("DeviceId", "b".to_variant())]),
    ]);
    let ids: Vec<_> = parse_devices(&reply).into_iter().map(|d| d.id).collect();
    assert_eq!(ids, ["a", "b"]);
    // The unwrapped array and garbage replies do not panic.
    assert_eq!(parse_devices(&reply.child_value(0)).len(), 2);
    assert!(parse_devices(&"x".to_variant()).is_empty());
    assert!(parse_devices(&glib::Variant::tuple_from_iter(["x".to_variant()])).is_empty());
    assert!(parse_devices(&().to_variant()).is_empty());
}

#[test]
fn parses_releases_and_remotes() {
    let reply = list(&[
        dict(&[
            ("Version", "2.0".to_variant()),
            ("Summary", "Fixes".to_variant()),
            ("DetailsUrl", "https://fwupd.org/lvfs/x".to_variant()),
            ("RemoteId", "lvfs".to_variant()),
            ("Size", 10u64.to_variant()),
        ]),
        dict(&[("Summary", "no version".to_variant())]),
    ]);
    let releases = parse_releases(&reply);
    assert_eq!(releases.len(), 1);
    assert_eq!(releases[0].version, "2.0");
    assert_eq!(releases[0].details_url, "https://fwupd.org/lvfs/x");

    let remotes = parse_remotes(&list(&[
        dict(&[
            ("RemoteId", "lvfs".to_variant()),
            ("Enabled", true.to_variant()),
            ("Type", 1u32.to_variant()),
            ("ModificationTime", 1000u64.to_variant()),
        ]),
        dict(&[
            ("RemoteId", "bad".to_variant()),
            ("Enabled", "yes".to_variant()),
        ]),
        dict(&[("Enabled", true.to_variant())]),
    ]));
    assert_eq!(remotes.len(), 2);
    assert_eq!(remotes[0].modification_time, 1000);
    assert!(!remotes[1].enabled);
}

#[test]
fn daemon_properties_tolerate_absence_and_wrong_types() {
    let present = dict(&[
        ("BatteryLevel", 20u32.to_variant()),
        ("BatteryThreshold", 50u32.to_variant()),
    ]);
    let lookup = |d: &glib::Variant| {
        let d = glib::VariantDict::new(Some(d));
        daemon_props(move |key| d.lookup_value(key, None))
    };
    assert_eq!(
        lookup(&present),
        DaemonProps {
            battery_level: Some(20),
            battery_threshold: Some(50)
        }
    );
    assert_eq!(lookup(&dict(&[])), DaemonProps::default());
    let wrong = dict(&[("BatteryLevel", true.to_variant())]);
    assert_eq!(lookup(&wrong), DaemonProps::default());
}

#[test]
fn probe_needs_an_owner_or_an_activatable_name() {
    let owner = |b: bool| (b,).to_variant();
    let names = |n: &[&str]| (n.iter().map(ToString::to_string).collect::<Vec<_>>(),).to_variant();
    assert!(fwupd_listed(Some(&owner(true)), Some(&names(&[]))));
    assert!(fwupd_listed(
        Some(&owner(false)),
        Some(&names(&["org.freedesktop.fwupd"]))
    ));
    assert!(!fwupd_listed(
        Some(&owner(false)),
        Some(&names(&["org.other"]))
    ));
    assert!(!fwupd_listed(None, None));
    assert!(!fwupd_listed(
        Some(&"junk".to_variant()),
        Some(&1u32.to_variant())
    ));
}

#[test]
fn nothing_to_do_is_not_an_error() {
    assert!(is_no_upgrades_error("org.freedesktop.fwupd.NothingToDo"));
    // A vanished device is an error, not an empty answer.
    assert!(!is_no_upgrades_error("org.freedesktop.fwupd.NotFound"));
    assert!(!is_no_upgrades_error("org.freedesktop.fwupd.Internal"));
}

#[test]
fn parses_problems_and_update_state() {
    let device = parse_device(&dict(&[
        ("DeviceId", "id".to_variant()),
        ("Problems", ((1u64 << 4) | (1 << 5)).to_variant()),
        ("UpdateState", 3u32.to_variant()),
        ("UpdateError", "battery".to_variant()),
        ("Flags", ((1u64 << 37) | (1 << 45)).to_variant()),
    ]))
    .unwrap();
    assert_eq!(device.problems, (1 << 4) | (1 << 5));
    assert_eq!(device.update_state, update_state::FAILED);
    assert_eq!(device.update_error, "battery");
    assert!(device.affects_fde());
    assert!(device.flag_labels().contains(&"Affects disk encryption"));
    assert_eq!(device.last_update_failure(), Some("battery"));
    assert_eq!(self::device(0).last_update_failure(), None);
    // Wrong types fall back to nothing.
    let odd = parse_device(&dict(&[
        ("DeviceId", "id".to_variant()),
        ("Problems", "x".to_variant()),
        ("UpdateState", true.to_variant()),
        ("UpdateError", 4u32.to_variant()),
    ]))
    .unwrap();
    assert_eq!((odd.problems, odd.update_state), (0, 0));
    assert_eq!(odd.update_error, "");
}

#[test]
fn problem_bits_have_reasons() {
    assert!(problem_reasons(0).is_empty());
    assert_eq!(
        problem_reasons((1 << 4) | (1 << 5)),
        ["AC power is required", "the laptop lid is closed"]
    );
    assert_eq!(problem_reasons(1 << 10), ["the device is in use"]);
    assert_eq!(problem_reasons(1 << 40), ["fwupd reports another problem"]);
    assert_eq!(problem_reasons((1 << 0) | (1 << 40)).len(), 2);
    // Every defined bit is distinct and has text.
    let mut seen = 0u64;
    for (bit, text) in PROBLEMS {
        assert_eq!(seen & bit, 0);
        assert!(!text.is_empty());
        seen |= bit;
    }
}

#[test]
fn nothing_to_do_means_no_devices() {
    assert!(is_nothing_to_do("org.freedesktop.fwupd.NothingToDo"));
    assert!(!is_nothing_to_do("org.freedesktop.fwupd.NotFound"));
    assert!(!is_nothing_to_do(
        "org.freedesktop.DBus.Error.ServiceUnknown"
    ));
}

fn remote(id: &str, enabled: bool, kind: u32, mtime: u64) -> FwRemote {
    FwRemote {
        id: id.into(),
        enabled,
        kind,
        modification_time: mtime,
    }
}

#[test]
fn metadata_age_is_the_worst_enabled_download_remote() {
    let day = STALE_AFTER_SECS;
    let now = 10 * day;
    assert_eq!(metadata_age(&[], now), MetadataAge::NoRemotes);
    // Local and disabled remotes do not count, even when missing.
    assert_eq!(
        metadata_age(
            &[remote("l", true, 2, 0), remote("d", false, 1, u64::MAX)],
            now
        ),
        MetadataAge::NoRemotes
    );
    // Mixed ages: the stalest one is reported.
    assert_eq!(
        metadata_age(
            &[
                remote("a", true, 1, now - 50),
                remote("b", true, 1, now - 100)
            ],
            now
        ),
        MetadataAge::Age {
            secs: 100,
            remote: "b".into()
        }
    );
    assert_eq!(
        metadata_age(
            &[
                remote("b", true, 1, now - 100),
                remote("a", true, 1, now - 50)
            ],
            now
        ),
        MetadataAge::Age {
            secs: 100,
            remote: "b".into()
        }
    );
}

#[test]
fn missing_metadata_never_looks_fresh() {
    let now = 10 * STALE_AFTER_SECS;
    // fwupd's missing-cache sentinel and 0 are both "never".
    for mtime in [u64::MAX, 0, now + 1] {
        let age = metadata_age(&[remote("lvfs", true, 1, mtime)], now);
        assert_eq!(age, MetadataAge::Missing("lvfs".into()), "{mtime}");
        assert!(age.is_stale());
        assert!(age.banner().unwrap().contains("never been downloaded"));
    }
    // One fresh and one missing remote: missing wins, in either order.
    let fresh = remote("fresh", true, 1, now - 5);
    let missing = remote("gone", true, 1, u64::MAX);
    for remotes in [[fresh.clone(), missing.clone()], [missing, fresh]] {
        assert_eq!(
            metadata_age(&remotes, now),
            MetadataAge::Missing("gone".into())
        );
    }
}

#[test]
fn stale_banner_counts_days() {
    let day = STALE_AFTER_SECS;
    let age = |secs| MetadataAge::Age {
        secs,
        remote: "lvfs".into(),
    };
    assert_eq!(age(day - 1).banner(), None);
    assert!(!age(day - 1).is_stale());
    assert!(MetadataAge::NoRemotes.banner().is_some());
    assert_eq!(
        age(day).banner().as_deref(),
        Some("Firmware metadata for \"lvfs\" is 1 day old")
    );
    assert_eq!(
        age(3 * day + 5).banner().as_deref(),
        Some("Firmware metadata for \"lvfs\" is 3 days old")
    );
}

fn device(flags: u64) -> FwDevice {
    FwDevice {
        id: "abc".into(),
        name: "d".into(),
        version: "1.0".into(),
        flags,
        ..FwDevice::default()
    }
}

fn props(level: u32, threshold: u32) -> DaemonProps {
    DaemonProps {
        battery_level: Some(level),
        battery_threshold: Some(threshold),
    }
}

#[test]
fn battery_gate_needs_valid_values_below_threshold() {
    assert!(!battery_too_low(DaemonProps::default()));
    assert!(battery_too_low(props(20, 50)));
    assert!(battery_too_low(props(0, 1)));
    assert!(!battery_too_low(props(50, 50)));
    assert!(!battery_too_low(props(80, 50)));
    // 101 means unknown or on AC; out-of-range values never warn.
    assert!(!battery_too_low(props(101, 50)));
    assert!(!battery_too_low(props(20, 101)));
    assert!(!battery_too_low(props(20, 200)));
    assert!(!battery_too_low(DaemonProps {
        battery_level: Some(5),
        ..DaemonProps::default()
    }));
}

#[test]
fn install_is_gated() {
    let ok = device(device_flags::UPDATABLE);
    let none = DaemonProps::default();
    assert_eq!(install_block(&ok, none, true), None);
    assert_eq!(
        install_block(&ok, none, false),
        Some(InstallBlock::NoRelease)
    );
    assert_eq!(
        install_block(&device(device_flags::INTERNAL), none, true),
        Some(InstallBlock::NotUpdatable)
    );
    assert_eq!(
        install_block(
            &device(device_flags::UPDATABLE | device_flags::LOCKED),
            none,
            true
        ),
        Some(InstallBlock::Locked)
    );
    // A device that must install every intermediate release is not
    // offered a single-release confirmation.
    assert_eq!(
        install_block(
            &device(device_flags::UPDATABLE | device_flags::INSTALL_ALL_RELEASES),
            none,
            true
        ),
        Some(InstallBlock::SequentialReleases)
    );
    assert_eq!(
        install_block(&ok, props(10, 30), true),
        Some(InstallBlock::BatteryLow {
            level: 10,
            threshold: 30
        })
    );
    assert_eq!(install_block(&ok, props(101, 30), true), None);
    let mut odd = ok.clone();
    odd.id = "--force".into();
    assert_eq!(
        install_block(&odd, none, true),
        Some(InstallBlock::InvalidId)
    );
}

#[test]
fn device_problems_and_hidden_updates_block_installs() {
    let none = DaemonProps::default();
    // fwupd marks a device with a problem updatable-hidden.
    let mut hidden = device(device_flags::UPDATABLE_HIDDEN | device_flags::REQUIRE_AC);
    hidden.problems = 1 << 4;
    let block = install_block(&hidden, none, true).unwrap();
    assert_eq!(block, InstallBlock::Problems(1 << 4));
    assert!(block.message().contains("AC power is required"));
    // Hidden without a stated problem is still not installable.
    let hidden_only = device(device_flags::UPDATABLE_HIDDEN);
    assert_eq!(
        install_block(&hidden_only, none, true),
        Some(InstallBlock::NotUpdatable)
    );
    // Each blocking problem blocks, even with UPDATABLE still set.
    for (bit, _) in PROBLEMS {
        let mut d = device(device_flags::UPDATABLE);
        d.problems = bit;
        assert_eq!(
            install_block(&d, none, true),
            Some(InstallBlock::Problems(bit))
        );
    }
    let mut lid = device(device_flags::UPDATABLE);
    lid.problems = 1 << 5;
    assert!(install_block(&lid, none, true)
        .unwrap()
        .message()
        .contains("lid"));
}

#[test]
fn a_composite_sibling_that_affects_fde_needs_the_acknowledgment() {
    let mk = |id: &str, composite: &str, flags: u64| FwDevice {
        id: id.into(),
        composite_id: composite.into(),
        flags,
        ..device(flags)
    };
    let me = mk("me", "dock", device_flags::UPDATABLE);
    let fde = device_flags::AFFECTS_FDE;
    let devices = [
        me.clone(),
        mk("other-dock", "other", fde),
        mk("plain", "dock", device_flags::UPDATABLE),
    ];
    assert!(!composite_fde_sibling(&me, &devices));
    // Even a sibling that is not updatable (and so never listed as
    // affected) counts.
    let mut devices = devices.to_vec();
    devices.push(mk("hub", "dock", fde));
    assert!(composite_fde_sibling(&me, &devices));
    assert!(!consent_complete(&me, &[], true, false));
    assert!(consent_complete(&me, &[], true, true));
    assert!(install_affects_fde(&me, &[], true));
    // No composite id: nothing is shared, even with other id-less devices.
    let lone = mk("lone", "", device_flags::UPDATABLE);
    devices.push(mk("x", "", fde));
    assert!(!composite_fde_sibling(&lone, &devices));
    // A device is not its own sibling.
    let own = mk("own", "dock", fde);
    assert!(!composite_fde_sibling(&own, std::slice::from_ref(&own)));
}

#[test]
fn a_changed_composite_fde_impact_is_refused_before_launch() {
    let device0 = device(device_flags::UPDATABLE);
    let mut approved = approve(&device0, "2.0");
    let rel = [release("2.0")];
    let none = DaemonProps::default();
    let check =
        |a: &Approved, now: bool| revalidate_install(a, Some(&device0), &rel, &rel, &[], now, none);
    assert!(check(&approved, false).is_ok());
    assert!(check(&approved, true).unwrap_err().contains("composite"));
    approved.composite_fde = true;
    assert!(check(&approved, true).is_ok());
    assert!(check(&approved, false).is_err());
}

#[test]
fn disk_encryption_needs_an_acknowledgment() {
    let plain = device(device_flags::UPDATABLE);
    let fde = device(device_flags::UPDATABLE | device_flags::AFFECTS_FDE);
    assert!(consent_complete(&plain, &[], false, false));
    assert!(consent_complete(&plain, &[], false, true));
    assert!(!consent_complete(&fde, &[], false, false));
    assert!(consent_complete(&fde, &[], false, true));
    // Any affected component needs it too.
    let hub = FwAffected {
        affects_fde: true,
        ..affected("hub")
    };
    assert!(!consent_complete(
        &plain,
        &[affected("x"), hub.clone()],
        false,
        false
    ));
    assert!(consent_complete(&plain, &[affected("x"), hub], false, true));
    assert!(consent_complete(&plain, &[affected("x")], false, false));
}

fn affected(id: &str) -> FwAffected {
    FwAffected {
        id: id.into(),
        name: id.into(),
        from_version: "1".into(),
        to_version: "2".into(),
        affects_fde: false,
    }
}

fn release(version: &str) -> FwRelease {
    FwRelease {
        version: version.into(),
        checksums: vec![format!("sum-{version}")],
        ..FwRelease::default()
    }
}

fn release_with(version: &str, sum: &str) -> FwRelease {
    FwRelease {
        version: version.into(),
        checksums: vec![sum.into()],
        ..FwRelease::default()
    }
}

fn approve(device: &FwDevice, version: &str) -> Approved {
    Approved {
        device: device.clone(),
        release: release(version),
        affected: Vec::new(),
        composite_fde: false,
    }
}

#[test]
fn checksums_and_composite_ids_are_parsed() {
    assert_eq!(parse_checksums("AB12, cd34,,"), ["ab12", "cd34"]);
    assert!(parse_checksums("").is_empty());
    let rel = parse_release(&dict(&[
        ("Version", "1".to_variant()),
        ("Checksum", "AA,bb".to_variant()),
    ]))
    .unwrap();
    assert_eq!(rel.checksums, ["aa", "bb"]);
    assert!(same_cabinet(&rel, &release_with("9", "bb")));
    assert!(!same_cabinet(&rel, &release_with("1", "cc")));
    assert!(!same_cabinet(&FwRelease::default(), &FwRelease::default()));
    let dev = parse_device(&dict(&[
        ("DeviceId", "d".to_variant()),
        ("CompositeId", "dock1".to_variant()),
    ]))
    .unwrap();
    assert_eq!(dev.composite_id, "dock1");
}

#[test]
fn composite_siblings_share_a_composite_id_and_are_updatable() {
    let mk = |id: &str, composite: &str, flags: u64| FwDevice {
        id: id.into(),
        composite_id: composite.into(),
        flags,
        ..FwDevice::default()
    };
    let upd = device_flags::UPDATABLE;
    let me = mk("a", "dock", upd);
    let devices = [
        me.clone(),
        mk("b", "dock", upd),
        mk("c", "dock", 0),
        mk("d", "other", upd),
        mk("e", "", upd),
    ];
    let ids: Vec<_> = composite_siblings(&me, &devices)
        .iter()
        .map(|d| d.id.clone())
        .collect();
    assert_eq!(ids, ["b"]);
    // No composite id: no siblings, even if others have none either.
    let lone = mk("e", "", upd);
    assert!(composite_siblings(&lone, &devices).is_empty());
}

#[test]
fn a_sibling_is_affected_by_the_same_cabinet_at_another_version() {
    let sibling = FwDevice {
        id: "hub".into(),
        name: "Hub".into(),
        version: "1.0".into(),
        flags: device_flags::UPDATABLE | device_flags::AFFECTS_FDE,
        ..FwDevice::default()
    };
    let cabinet = release_with("2.0", "same");
    let hit = affected_by(
        &cabinet,
        &sibling,
        &[release_with("0.9", "other"), release_with("1.5", "same")],
    )
    .unwrap();
    assert_eq!(hit.to_version, "1.5");
    assert_eq!(hit.from_version, "1.0");
    assert!(hit.affects_fde);
    // Same cabinet but already at that version: fwupd skips it.
    assert!(affected_by(&cabinet, &sibling, &[release_with("1.0", "same")]).is_none());
    assert!(affected_by(&cabinet, &sibling, &[release_with("3", "x")]).is_none());
    assert!(affected_by(&cabinet, &sibling, &[]).is_none());
}

#[test]
fn revalidation_requires_the_exact_reviewed_release() {
    let device0 = device(device_flags::UPDATABLE);
    let approved = approve(&device0, "2.0");
    let none = DaemonProps::default();
    let releases = [release("2.0"), release("1.5")];
    let check = |fresh: Option<&FwDevice>, version: &str, releases: &[FwRelease], p| {
        revalidate_install(
            &approve(&device0, version),
            fresh,
            releases,
            releases,
            &[],
            false,
            p,
        )
    };
    assert!(revalidate_install(
        &approved,
        Some(&device0),
        &releases,
        &releases,
        &[],
        false,
        none
    )
    .is_ok());
    let fresh = Some(&device0);
    // An older approved release is fine as long as it is still offered.
    assert!(check(fresh, "1.5", &releases, none).is_ok());
    // A newer release appeared: the approved one is still exact.
    assert!(check(fresh, "2.0", &[release("3.0"), release("2.0")], none).is_ok());
    // The approved release is gone.
    assert!(check(fresh, "2.0", &[release("3.0")], none)
        .unwrap_err()
        .contains("no longer offers the reviewed package for version 2.0"));
    assert!(check(fresh, "2.0", &[], none).is_err());
    assert!(check(None, "2.0", &releases, none)
        .unwrap_err()
        .contains("no longer listed"));
    // Device changed underneath.
    let mut changed = device0.clone();
    changed.version = "1.1".into();
    assert!(check(Some(&changed), "2.0", &releases, none).is_err());
    let mut fde = device0.clone();
    fde.flags |= device_flags::AFFECTS_FDE;
    assert!(check(Some(&fde), "2.0", &releases, none).is_err());
    // Newly blocked: problem or low battery.
    let mut blocked = device0.clone();
    blocked.problems = 1 << 4;
    assert!(check(Some(&blocked), "2.0", &releases, none).is_err());
    assert!(check(fresh, "2.0", &releases, props(5, 30)).is_err());
}

#[test]
fn the_same_version_with_another_checksum_is_refused() {
    let device0 = device(device_flags::UPDATABLE);
    let approved = approve(&device0, "2.0");
    let none = DaemonProps::default();
    let check = |releases: &[FwRelease]| {
        revalidate_install(
            &approved,
            Some(&device0),
            releases,
            releases,
            &[],
            false,
            none,
        )
    };
    // A different cabinet replaced the reviewed one.
    let swapped = [release_with("2.0", "evil")];
    assert!(check(&swapped).unwrap_err().contains("no longer offers"));
    // Two cabinets with that version: fwupdmgr could pick either.
    let both = [release_with("2.0", "evil"), release("2.0")];
    assert!(check(&both)
        .unwrap_err()
        .contains("more than one different"));
    // The same cabinet listed from two remotes is fine.
    assert!(check(&[release("2.0"), release("2.0")]).is_ok());
    // A release without a checksum cannot be pinned.
    let mut unpinned = approved.clone();
    unpinned.release.checksums.clear();
    assert!(revalidate_install(
        &unpinned,
        Some(&device0),
        &[release("2.0")],
        &[],
        &[],
        false,
        none
    )
    .unwrap_err()
    .contains("no checksum"));
}

#[test]
fn versions_are_compared_conservatively() {
    use VersionMatch::*;
    assert_eq!(version_match("1.2", "1.2"), Same);
    assert_eq!(version_match("1.2", "1.2.0"), Same);
    assert_eq!(version_match("01.2", "1.2.0.0"), Same);
    assert_eq!(version_match("1.2", "1.20"), Different);
    assert_eq!(version_match("1.2", "1.2.1"), Different);
    assert_eq!(version_match("1.10", "1.1"), Different);
    assert_eq!(version_match("0x0102", "0x0103"), Different);
    assert_eq!(version_match("0x0102", "0x102"), Unsure);
    assert_eq!(version_match("1.2-rc1", "1.2.rc1"), Unsure);
    assert_eq!(version_match("1.2.0", "1.2-rc1"), Different);
    // fwupd reads each dotted segment as an integer.
    assert_eq!(version_match("1.2", "1.+2"), Same);
    assert_eq!(version_match("1.2", "1. 2"), Same);
    assert_eq!(version_match("1.2", "1.02"), Same);
    assert_eq!(version_match("1.2a", "1.2b"), Different);
    assert_eq!(version_match("1.2~rc", "1.2"), Different);
    // An integer version may be rewritten as a dotted one (hex format).
    assert_eq!(version_match("0x0102", "0.1.2"), Unsure);
    assert_eq!(version_match("258", "0x102"), Unsure);
    assert_eq!(version_match("0x0102", "1.5"), Unsure);
}

#[test]
fn dotted_spellings_of_one_version_need_the_same_cabinet() {
    let device0 = device(device_flags::UPDATABLE);
    let approved = approve(&device0, "1.2");
    let offered = [release("1.2")];
    let check = |all: &[FwRelease]| {
        revalidate_install(
            &approved,
            Some(&device0),
            &offered,
            all,
            &[],
            false,
            DaemonProps::default(),
        )
    };
    assert!(check(&[release_with("1.+2", "other"), release("1.2")])
        .unwrap_err()
        .contains("more than one"));
    assert!(check(&[release("1.2"), release_with("1.+2", "sum-1.2")]).is_ok());
}

#[test]
fn get_releases_with_the_same_version_must_be_the_same_cabinet() {
    let device0 = device(device_flags::UPDATABLE);
    let approved = approve(&device0, "1.2");
    let none = DaemonProps::default();
    let offered = [release("1.2")];
    let check = |all: &[FwRelease]| {
        revalidate_install(&approved, Some(&device0), &offered, all, &[], false, none)
    };
    assert!(check(&[release("1.2"), release("1.1")]).is_ok());
    // Same version on another branch/remote with another checksum.
    assert!(check(&[release("1.2"), release_with("1.2", "branch")]).is_err());
    // "1.2.0" is the same version to fwupd.
    assert!(check(&[release("1.2"), release_with("1.2.0", "other")])
        .unwrap_err()
        .contains("more than one"));
    // Same cabinet under the other spelling is fine.
    assert!(check(&[release("1.2"), release_with("1.2.0", "sum-1.2")]).is_ok());
    // Hex vs. plain spelling: cannot tell, refuse.
    let hex = approve(&device0, "0x0102");
    let offered_hex = [release("0x0102")];
    assert!(revalidate_install(
        &hex,
        Some(&device0),
        &offered_hex,
        &[release("0x0102"), release_with("0x102", "z")],
        &[],
        false,
        none
    )
    .unwrap_err()
    .contains("cannot"));
}

#[test]
fn a_changed_composite_id_is_refused() {
    let device0 = device(device_flags::UPDATABLE);
    let approved = approve(&device0, "2.0");
    let mut moved = device0.clone();
    moved.composite_id = "dock".into();
    let rel = [release("2.0")];
    assert!(revalidate_install(
        &approved,
        Some(&moved),
        &rel,
        &rel,
        &[],
        false,
        DaemonProps::default()
    )
    .unwrap_err()
    .contains("composite"));
}

#[test]
fn the_affected_set_must_not_change() {
    let device0 = device(device_flags::UPDATABLE);
    let mut approved = approve(&device0, "2.0");
    approved.affected = vec![affected("b"), affected("a")];
    let none = DaemonProps::default();
    let rel = [release("2.0")];
    let check = |now: &[FwAffected]| {
        revalidate_install(&approved, Some(&device0), &rel, &rel, now, false, none)
    };
    assert!(check(&[affected("a"), affected("b")]).is_ok());
    assert!(check(&[affected("a")]).is_err());
    assert!(check(&[affected("a"), affected("b"), affected("c")]).is_err());
    let fde = FwAffected {
        affects_fde: true,
        ..affected("b")
    };
    assert!(check(&[affected("a"), fde]).is_err());
}

#[test]
fn install_is_only_reported_when_it_took_effect() {
    let before = device(device_flags::UPDATABLE);
    let verify = |after: &FwDevice, tail| verify_install(&before, Some(after), "2.0", tail);
    let mut after = before.clone();
    after.version = "2.0".into();
    assert_eq!(verify(&after, ""), InstallOutcome::Updated("2.0".into()));
    // Another version than the approved one is not "updated".
    let mut other = before.clone();
    other.version = "1.9".into();
    assert!(matches!(
        verify(&other, "tail"),
        InstallOutcome::NotApplied(m) if m.contains("1.9") && m.contains("2.0")
    ));
    // A missing version cannot be verified.
    let mut blank = before.clone();
    blank.version = String::new();
    assert!(matches!(verify(&blank, ""), InstallOutcome::Unverified(_)));
    // Staged only if the update state changed during this operation.
    let mut staged = before.clone();
    staged.update_state = update_state::NEEDS_REBOOT;
    assert_eq!(verify(&staged, ""), InstallOutcome::Pending);
    staged.update_state = update_state::PENDING;
    assert_eq!(verify(&staged, ""), InstallOutcome::Pending);
    // Already pending before: no change, no claim.
    let mut was_pending = before.clone();
    was_pending.update_state = update_state::PENDING;
    assert!(matches!(
        verify_install(&was_pending, Some(&was_pending), "2.0", ""),
        InstallOutcome::NotApplied(_)
    ));
    // Flags alone (UEFI devices advertise NEEDS_REBOOT up front) prove nothing.
    let mut reboot = before.clone();
    reboot.flags |= device_flags::NEEDS_REBOOT | device_flags::NEEDS_SHUTDOWN;
    reboot.problems = 1 << 3;
    assert!(matches!(verify(&reboot, ""), InstallOutcome::NotApplied(_)));
    // A power-blocked run exits 0 but changes nothing.
    let mut failed = before.clone();
    failed.update_state = update_state::FAILED;
    failed.update_error = "Not enough battery".into();
    assert!(matches!(
        verify(&failed, "tail"),
        InstallOutcome::NotApplied(m) if m.contains("Not enough battery")
    ));
    assert!(matches!(
        verify(&before, "Nothing to do"),
        InstallOutcome::NotApplied(m) if m.contains("Nothing to do")
    ));
    assert!(matches!(
        verify(&before, ""),
        InstallOutcome::NotApplied(m) if m.contains("no reason")
    ));
    assert_eq!(
        verify_install(&before, None, "2.0", ""),
        InstallOutcome::DeviceGone
    );
}

#[test]
fn refresh_is_forced_only_for_stale_data_and_never_without_remotes() {
    let fresh = MetadataAge::Age {
        secs: 60,
        remote: "lvfs".into(),
    };
    let stale = MetadataAge::Age {
        secs: STALE_AFTER_SECS,
        remote: "lvfs".into(),
    };
    let missing = MetadataAge::Missing("lvfs".into());
    let plan = |age: Option<&MetadataAge>, cooling| refresh_plan(age, cooling);
    assert_eq!(plan(Some(&fresh), false), RefreshPlan::Run { force: false });
    assert_eq!(plan(Some(&stale), false), RefreshPlan::Run { force: true });
    assert_eq!(
        plan(Some(&missing), false),
        RefreshPlan::Run { force: true }
    );
    assert!(matches!(
        plan(Some(&MetadataAge::NoRemotes), false),
        RefreshPlan::Disabled(r) if r.contains("No enabled")
    ));
    assert!(matches!(plan(None, false), RefreshPlan::Disabled(_)));
    // Right after a successful refresh the button waits.
    assert!(matches!(plan(Some(&stale), true), RefreshPlan::Disabled(_)));
    assert!(MetadataAge::NoRemotes
        .banner()
        .unwrap()
        .contains("nothing to refresh"));
}

#[test]
fn refresh_success_needs_a_remote_whose_time_advanced() {
    let r = |id: &str, enabled, kind, t| remote(id, enabled, kind, t);
    let before = [r("lvfs", true, 1, 100), r("vendor", true, 1, u64::MAX)];
    // Unchanged times: nothing was refreshed.
    assert!(advanced_remotes(&before, &before).is_empty());
    // One advanced, one still missing.
    let after = [r("lvfs", true, 1, 200), r("vendor", true, 1, u64::MAX)];
    assert_eq!(advanced_remotes(&before, &after), ["lvfs"]);
    // A missing cache that now exists counts.
    let after = [r("lvfs", true, 1, 100), r("vendor", true, 1, 50)];
    assert_eq!(advanced_remotes(&before, &after), ["vendor"]);
    // Time going backwards, disabled and non-download remotes do not.
    let after = [
        r("lvfs", true, 1, 50),
        r("vendor", false, 1, 500),
        r("local", true, 0, 500),
    ];
    assert!(advanced_remotes(&before, &after).is_empty());
    let ok: Result<(), String> = Ok(());
    let nothing: Result<(), String> = Err("Nothing to do: fwupd reports".into());
    let adv = ["lvfs".to_string()];
    assert_eq!(
        refresh_outcome(&adv, true, &ok),
        (
            "Firmware metadata refreshed (lvfs).".to_string(),
            RefreshKind::Refreshed
        )
    );
    // Stale data that did not move is a failure.
    assert_eq!(refresh_outcome(&[], true, &ok).1, RefreshKind::Failed);
    assert_eq!(refresh_outcome(&[], true, &nothing).1, RefreshKind::Failed);
    // Recent data that fwupdmgr declined to download is fine.
    assert_eq!(refresh_outcome(&[], false, &ok).1, RefreshKind::UpToDate);
    let up = refresh_outcome(&[], false, &nothing);
    assert_eq!(up.1, RefreshKind::UpToDate);
    assert!(up.0.contains("already up to date"));
    // A failure after some remotes advanced is not a clean refresh.
    let partial = refresh_outcome(&adv, true, &Err("fwupdmgr failed (exit status 1)".into()));
    assert_eq!(partial.1, RefreshKind::Failed);
    assert!(partial.0.contains("lvfs") && partial.0.contains("exit status 1"));
    assert_eq!(
        refresh_outcome(&adv, true, &nothing).1,
        RefreshKind::Refreshed
    );
    // Other errors stay errors.
    let broken: Result<(), String> = Err("fwupdmgr failed (exit status 1)".into());
    assert_eq!(refresh_outcome(&[], false, &broken).1, RefreshKind::Failed);
}

#[test]
fn probe_keeps_bus_errors_unless_fwupd_is_listed() {
    let owner = |b: bool| Ok((b,).to_variant());
    let names =
        |n: &[&str]| Ok((n.iter().map(ToString::to_string).collect::<Vec<_>>(),).to_variant());
    let err = |m: &str| Err::<glib::Variant, String>(m.to_string());
    let listed = probe_result(owner(true), err("boom"));
    assert!(listed.listed && listed.errors.is_empty());
    let both = probe_result(err("a"), err("b"));
    assert!(!both.listed);
    assert_eq!(both.errors, ["NameHasOwner: a", "ListActivatableNames: b"]);
    let one = probe_result(owner(false), err("b"));
    assert_eq!(one.errors, ["ListActivatableNames: b"]);
    let clean = probe_result(owner(false), names(&["x"]));
    assert!(!clean.listed && clean.errors.is_empty());
}

#[test]
fn output_tail_keeps_the_last_lines() {
    let lines: Vec<String> = ["a", "", "b", "  ", "c", "d"]
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(tail_lines(&lines, 2), "c / d");
    assert_eq!(tail_lines(&lines, 10), "a / b / c / d");
    assert_eq!(tail_lines(&[], 3), "");
}

#[test]
fn owner_changes_map_to_service_events() {
    assert_eq!(owner_transition(true, false), Some(ServiceEvent::Stopped));
    assert_eq!(owner_transition(false, true), Some(ServiceEvent::Started));
    assert_eq!(owner_transition(true, true), None);
    assert_eq!(owner_transition(false, false), None);
}

#[test]
fn command_lines() {
    assert_eq!(refresh_args(true), ["refresh", "--force"]);
    assert_eq!(refresh_args(false), ["refresh"]);
    assert_eq!(
        install_args("0123abcd", "1.2.3").unwrap(),
        [
            "install",
            "0123abcd",
            "1.2.3",
            "--assume-yes",
            "--no-reboot-check"
        ]
    );
    assert!(install_args("0123abcd", "0x01020304").is_some());
    assert!(install_args("0123abcd", "1.2-rc1+b3").is_some());
    for bad in ["", "-y", "--help", "a b", "a;b", "a\nb", "$(x)", "é"] {
        assert!(install_args(bad, "1.0").is_none(), "{bad:?}");
    }
    for bad in ["", "-1.0", "--force", "1 0", "1.0\n", "1.0é", "a\0b"] {
        assert!(install_args("0123abcd", bad).is_none(), "{bad:?}");
    }
    assert!(install_args(&"a".repeat(129), "1.0").is_none());
    assert!(install_args("0123abcd", &"1".repeat(129)).is_none());
}

#[test]
fn finds_fwupdmgr_only_if_executable() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let root = test_support::PrivateDir::new("fw-path");
    let (a, b) = (root.path().join("a"), root.path().join("b"));
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    for (dir, mode) in [(&a, 0o644), (&b, 0o755)] {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(dir.join("fwupdmgr"))
            .unwrap()
            .write_all(b"")
            .unwrap();
    }
    let path = std::env::join_paths([&a, &b]).unwrap();
    assert_eq!(find_fwupdmgr(&path), Some(b.join("fwupdmgr")));
    assert_eq!(find_fwupdmgr(a.as_os_str()), None);
    assert_eq!(find_fwupdmgr(std::ffi::OsStr::new("")), None);
}

#[test]
fn log_lines_are_cleaned() {
    assert_eq!(clean_log_line("plain"), "plain");
    assert_eq!(clean_log_line("\u{1b}[1;32mok\u{1b}[0m done"), "ok done");
    assert_eq!(clean_log_line("10%\r50%\r100%"), "100%");
    assert_eq!(clean_log_line("a\0b\u{7}c\td"), "abc\td");
    assert_eq!(clean_log_line("\u{1b}]0;title\u{7}text"), "text");
    assert_eq!(clean_log_line("\u{1b}[31"), "");
    assert_eq!(clean_log_line("x\u{1b}"), "x");
    assert_eq!(clean_log_line("\r"), "");
}

#[test]
fn line_splitter_handles_chunks_and_long_lines() {
    let mut splitter = LineSplitter::default();
    assert!(splitter.push(b"hel").is_empty());
    assert_eq!(splitter.push(b"lo\nwor"), ["hello"]);
    assert_eq!(splitter.push(b"ld\n\nrest"), ["world", ""]);
    assert_eq!(splitter.finish().as_deref(), Some("rest"));
    assert_eq!(splitter.finish(), None);
    let long = vec![b'x'; MAX_LINE * 2 + 3];
    let lines = splitter.push(&long);
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| l.len() == MAX_LINE));
    assert_eq!(splitter.finish().map(|l| l.len()), Some(3));
    // Invalid UTF-8 is replaced, not fatal.
    assert_eq!(splitter.push(b"a\xffb\n"), ["a\u{fffd}b"]);
}

#[test]
fn exit_status_text() {
    assert!(describe_exit(Some(0), false).is_ok());
    assert!(describe_exit(Some(2), false)
        .unwrap_err()
        .contains("Nothing to do"));
    assert!(describe_exit(Some(1), false)
        .unwrap_err()
        .contains("status 1"));
    assert!(describe_exit(None, false).is_err());
    assert!(describe_exit(Some(0), true).is_err());
}
