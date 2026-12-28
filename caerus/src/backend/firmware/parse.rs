// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading fwupd's replies. What is missing or odd is skipped, never a panic.
use super::device::FwDevice;
use super::{DaemonProps, FwRelease, FwRemote};

/// Entries of an `a{sv}` variant, or none for any other type.
fn dict_of(variant: &glib::Variant) -> Option<glib::VariantDict> {
    variant
        .type_()
        .is_subtype_of(glib::VariantTy::VARDICT)
        .then(|| glib::VariantDict::new(Some(variant)))
}

fn lookup_string(dict: &glib::VariantDict, key: &str) -> Option<String> {
    dict.lookup_value(key, None)?.get::<String>()
}

fn lookup_bool(dict: &glib::VariantDict, key: &str) -> Option<bool> {
    dict.lookup_value(key, None)?.get::<bool>()
}

/// An unsigned integer of any of the widths fwupd has used for a key.
fn lookup_uint(dict: &glib::VariantDict, key: &str) -> Option<u64> {
    let value = dict.lookup_value(key, None)?;
    value
        .get::<u64>()
        .or_else(|| value.get::<u32>().map(u64::from))
        .or_else(|| value.get::<u16>().map(u64::from))
        .or_else(|| value.get::<u8>().map(u64::from))
        .or_else(|| value.get::<i64>().and_then(|v| u64::try_from(v).ok()))
        .or_else(|| value.get::<i32>().and_then(|v| u64::try_from(v).ok()))
}

/// The dictionaries of a `aa{sv}` reply or of its `(aa{sv})` wrapper.
fn dict_list(reply: &glib::Variant) -> Vec<glib::Variant> {
    let list = if reply.type_().is_subtype_of(glib::VariantTy::TUPLE) {
        reply.try_child_value(0)
    } else {
        Some(reply.clone())
    };
    let Some(list) = list.filter(|l| {
        l.type_()
            .is_subtype_of(glib::VariantTy::new("aa{sv}").unwrap_or(glib::VariantTy::ANY))
    }) else {
        return Vec::new();
    };
    list.iter().collect()
}

pub fn parse_device(dict: &glib::Variant) -> Option<FwDevice> {
    let dict = dict_of(dict)?;
    let id = lookup_string(&dict, "DeviceId").filter(|id| !id.is_empty())?;
    let name = lookup_string(&dict, "Name")
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| "Unknown device".to_string());
    Some(FwDevice {
        id,
        name,
        vendor: lookup_string(&dict, "Vendor").unwrap_or_default(),
        version: lookup_string(&dict, "Version").unwrap_or_default(),
        summary: lookup_string(&dict, "Summary").unwrap_or_default(),
        flags: lookup_uint(&dict, "Flags").unwrap_or(0),
        problems: lookup_uint(&dict, "Problems").unwrap_or(0),
        update_state: lookup_uint(&dict, "UpdateState")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0),
        update_error: lookup_string(&dict, "UpdateError").unwrap_or_default(),
        composite_id: lookup_string(&dict, "CompositeId").unwrap_or_default(),
    })
}

/// Devices of a `GetDevices` reply, in the daemon's order.
pub fn parse_devices(reply: &glib::Variant) -> Vec<FwDevice> {
    dict_list(reply).iter().filter_map(parse_device).collect()
}

pub fn parse_release(dict: &glib::Variant) -> Option<FwRelease> {
    let dict = dict_of(dict)?;
    let version = lookup_string(&dict, "Version").filter(|v| !v.is_empty())?;
    Some(FwRelease {
        version,
        summary: lookup_string(&dict, "Summary").unwrap_or_default(),
        vendor: lookup_string(&dict, "Vendor").unwrap_or_default(),
        details_url: lookup_string(&dict, "DetailsUrl").unwrap_or_default(),
        remote_id: lookup_string(&dict, "RemoteId").unwrap_or_default(),
        checksums: lookup_string(&dict, "Checksum")
            .map(|joined| parse_checksums(&joined))
            .unwrap_or_default(),
    })
}

/// fwupd joins a release's checksums with commas (fwupd-release.c).
pub fn parse_checksums(joined: &str) -> Vec<String> {
    joined
        .split(',')
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| !c.is_empty())
        .collect()
}

/// Releases of a `GetUpgrades` reply, newest first as the daemon sorts them.
pub fn parse_releases(reply: &glib::Variant) -> Vec<FwRelease> {
    dict_list(reply).iter().filter_map(parse_release).collect()
}

pub fn parse_remote(dict: &glib::Variant) -> Option<FwRemote> {
    let dict = dict_of(dict)?;
    let id = lookup_string(&dict, "RemoteId").filter(|id| !id.is_empty())?;
    Some(FwRemote {
        id,
        enabled: lookup_bool(&dict, "Enabled").unwrap_or(false),
        kind: lookup_uint(&dict, "Type")
            .and_then(|k| u32::try_from(k).ok())
            .unwrap_or(0),
        modification_time: lookup_uint(&dict, "ModificationTime").unwrap_or(0),
    })
}

pub fn parse_remotes(reply: &glib::Variant) -> Vec<FwRemote> {
    dict_list(reply).iter().filter_map(parse_remote).collect()
}

/// Reads the gating properties through `get` (a D-Bus property cache, or a
/// dictionary in tests); anything missing or of another type stays `None`.
pub fn daemon_props(get: impl Fn(&str) -> Option<glib::Variant>) -> DaemonProps {
    DaemonProps {
        battery_level: get("BatteryLevel").and_then(|v| v.get::<u32>()),
        battery_threshold: get("BatteryThreshold").and_then(|v| v.get::<u32>()),
    }
}
