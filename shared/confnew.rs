//! Names of configuration files a package manager left next to a modified
//! one: XBPS writes `<base>.new-<version>_<revision>`, APK `<base>.apk-new`.
//! Shared by the GUI (listing) and the root helper (validation), so both
//! agree on what counts as a pending file. Pure string logic, no I/O.
#![allow(dead_code)]

/// Which package manager's naming scheme to recognise.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    Xbps,
    Apk,
}

/// Longest accepted path, matching Linux's `PATH_MAX`.
pub const MAX_PATH_BYTES: usize = 4096;

/// A pending file's name split into the file it was written next to and the
/// version suffix (XBPS only).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingName<'a> {
    pub base: &'a str,
    pub version: Option<&'a str>,
}

/// An XBPS `<version>_<revision>`: a version that starts with a digit and
/// uses only alphanumerics, `.`, `+` and `~`, then `_` and a numeric revision.
pub fn is_xbps_version(text: &str) -> bool {
    let Some((version, revision)) = text.rsplit_once('_') else {
        return false;
    };
    version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.~".contains(&b))
        && !revision.is_empty()
        && revision.bytes().all(|b| b.is_ascii_digit())
}

/// Splits a bare file name (no directory) into base name and version.
/// The base name must be non-empty.
pub fn parse_pending_name(file_name: &str, flavor: Flavor) -> Option<PendingName<'_>> {
    match flavor {
        Flavor::Apk => {
            let base = file_name.strip_suffix(".apk-new")?;
            (!base.is_empty()).then_some(PendingName {
                base,
                version: None,
            })
        }
        Flavor::Xbps => {
            // The version never contains ".new-", so the last occurrence is
            // the marker even when the base name itself contains one.
            let (base, version) = file_name.rsplit_once(".new-")?;
            (!base.is_empty() && is_xbps_version(version)).then_some(PendingName {
                base,
                version: Some(version),
            })
        }
    }
}

/// Checks an absolute pending-file path as the helper requires: under
/// `/etc/`, no `.`/`..`/empty components, no NUL, control characters or
/// whitespace, and a file name of the pending form. Returns the base path.
pub fn validate_pending_path(path: &str, flavor: Flavor) -> Result<String, &'static str> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("path is empty or too long");
    }
    if path.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("path contains control characters or whitespace");
    }
    if !path.starts_with('/') {
        return Err("path must be absolute");
    }
    let Some(inside) = path.strip_prefix("/etc/") else {
        return Err("path must be under /etc/");
    };
    if inside
        .split('/')
        .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err("path has an empty, '.' or '..' component");
    }
    let (dir, file_name) = path.rsplit_once('/').ok_or("path must be absolute")?;
    let pending = parse_pending_name(file_name, flavor)
        .ok_or("file name is not a pending configuration file")?;
    Ok(format!("{dir}/{}", pending.base))
}

/// What a reviewer saw of a file: device, inode, size, modification time and
/// status-change time (ns). The change time cannot be set by an editor that
/// preserves the modification time, so an in-place rewrite is still noticed.
/// The GUI sends it with every accept/discard so the helper can refuse
/// to act on a file that was replaced after it was reviewed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

impl Identity {
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            ino: meta.ino(),
            size: meta.size(),
            mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
            ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
        }
    }

    /// `dev:ino:size:mtime_ns:ctime_ns`, decimal.
    pub fn encode(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.dev, self.ino, self.size, self.mtime_ns, self.ctime_ns
        )
    }

    /// Strict inverse of `encode`: exactly five decimal fields, no signs
    /// except a leading `-` on the times, no spaces.
    pub fn parse(token: &str) -> Option<Self> {
        fn unsigned(field: &str) -> Option<u64> {
            if field.is_empty() || field.len() > 20 || !field.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            field.parse().ok()
        }
        fn time(field: &str) -> Option<i128> {
            let (negative, digits) = match field.strip_prefix('-') {
                Some(digits) => (true, digits),
                None => (false, field),
            };
            if digits.is_empty() || digits.len() > 30 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let magnitude: i128 = digits.parse().ok()?;
            Some(if negative { -magnitude } else { magnitude })
        }
        let mut fields = token.split(':');
        let (dev, ino, size, mtime, ctime) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        if fields.next().is_some() {
            return None;
        }
        Some(Self {
            dev: unsigned(dev)?,
            ino: unsigned(ino)?,
            size: unsigned(size)?,
            mtime_ns: time(mtime)?,
            ctime_ns: time(ctime)?,
        })
    }

    /// Everything but the change time: what must hold after the helper's own
    /// backup hard link bumped the base's ctime.
    pub fn same_except_ctime(&self, other: &Self) -> bool {
        Self {
            ctime_ns: 0,
            ..*self
        } == Self {
            ctime_ns: 0,
            ..*other
        }
    }
}

/// The helper line for accepting: `CONFNEW_ACCEPT <path> <pending> <base|->`.
pub fn accept_command(path: &str, pending: &Identity, base: Option<&Identity>) -> String {
    format!(
        "CONFNEW_ACCEPT {path} {} {}",
        pending.encode(),
        base.map_or_else(|| "-".to_string(), Identity::encode)
    )
}

/// The helper line for discarding: `CONFNEW_DISCARD <path> <pending>`.
pub fn discard_command(path: &str, pending: &Identity) -> String {
    format!("CONFNEW_DISCARD {path} {}", pending.encode())
}

/// Arguments of `CONFNEW_ACCEPT` (after the verb): single-space separated,
/// nothing else. The path is returned untouched for `validate_pending_path`.
pub fn parse_accept_args(rest: &str) -> Result<(&str, Identity, Option<Identity>), &'static str> {
    const BAD: &str = "expected: CONFNEW_ACCEPT <path> <pending-id> <base-id|->";
    let parts: Vec<&str> = rest.split(' ').collect();
    let [path, pending, base] = parts[..] else {
        return Err(BAD);
    };
    let pending = Identity::parse(pending).ok_or(BAD)?;
    let base = if base == "-" {
        None
    } else {
        Some(Identity::parse(base).ok_or(BAD)?)
    };
    Ok((path, pending, base))
}

/// Arguments of `CONFNEW_DISCARD` (after the verb).
pub fn parse_discard_args(rest: &str) -> Result<(&str, Identity), &'static str> {
    const BAD: &str = "expected: CONFNEW_DISCARD <path> <pending-id>";
    let parts: Vec<&str> = rest.split(' ').collect();
    let [path, pending] = parts[..] else {
        return Err(BAD);
    };
    Ok((path, Identity::parse(pending).ok_or(BAD)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xbps_versions() {
        for ok in [
            "1.2.3_4",
            "0.146_4",
            "20240101_1",
            "1.0beta2_10",
            "2.0+git~1_1",
        ] {
            assert!(is_xbps_version(ok), "{ok}");
        }
        for bad in [
            "", "1.2.3", "_1", "1.2_", "1.2_x", "a1_1", "1.2-3_1", "1_2_3x", "1 2_1",
        ] {
            assert!(!is_xbps_version(bad), "{bad}");
        }
    }

    #[test]
    fn names_split_into_base_and_version() {
        assert_eq!(
            parse_pending_name("hosts.new-0.146_4", Flavor::Xbps),
            Some(PendingName {
                base: "hosts",
                version: Some("0.146_4")
            })
        );
        assert_eq!(
            parse_pending_name("a.new-1_1.new-2.0_3", Flavor::Xbps).map(|p| p.base),
            Some("a.new-1_1")
        );
        assert_eq!(parse_pending_name("hosts.new-latest", Flavor::Xbps), None);
        assert_eq!(parse_pending_name(".new-1_1", Flavor::Xbps), None);
        assert_eq!(parse_pending_name("hosts.apk-new", Flavor::Xbps), None);
        assert_eq!(
            parse_pending_name("hosts.apk-new", Flavor::Apk),
            Some(PendingName {
                base: "hosts",
                version: None
            })
        );
        assert_eq!(parse_pending_name(".apk-new", Flavor::Apk), None);
        assert_eq!(parse_pending_name("hosts.new-1_1", Flavor::Apk), None);
    }

    #[test]
    fn paths_are_validated() {
        assert_eq!(
            validate_pending_path("/etc/ssh/sshd_config.new-9.8_1", Flavor::Xbps),
            Ok("/etc/ssh/sshd_config".to_string())
        );
        assert_eq!(
            validate_pending_path("/etc/fstab.apk-new", Flavor::Apk),
            Ok("/etc/fstab".to_string())
        );
        for bad in [
            "",
            "etc/hosts.new-1_1",
            "/usr/etc/hosts.new-1_1",
            "/etc/hosts.new-1_1/",
            "/etc/../etc/hosts.new-1_1",
            "/etc/./hosts.new-1_1",
            "/etc//hosts.new-1_1",
            "/etc/hosts.new-1_1\n",
            "/etc/ho sts.new-1_1",
            "/etc/hosts\0.new-1_1",
            "/etc/hosts",
            "/etc/hosts.apk-new",
            "/etc/",
            "/etc",
            "/etc/.new-1_1",
        ] {
            assert!(validate_pending_path(bad, Flavor::Xbps).is_err(), "{bad:?}");
        }
        assert!(validate_pending_path("/etc/hosts.new-1_1", Flavor::Apk).is_err());
        assert!(
            validate_pending_path(&format!("/etc/{}", "a".repeat(5000)), Flavor::Xbps).is_err()
        );
    }

    #[test]
    fn identities_round_trip_and_reject_malformed_tokens() {
        let id = Identity {
            dev: 2049,
            ino: 99,
            size: 12,
            mtime_ns: 1_700_000_000_123_456_789,
            ctime_ns: 1_700_000_001_000_000_001,
        };
        assert_eq!(Identity::parse(&id.encode()), Some(id));
        let negative = Identity { mtime_ns: -5, ..id };
        assert_eq!(Identity::parse(&negative.encode()), Some(negative));
        for bad in [
            "",
            "1:2:3",
            "1:2:3:4",
            "1:2:3:4:5:6",
            "1:2:3:4:",
            "a:2:3:4:5",
            "-1:2:3:4:5",
            "+1:2:3:4:5",
            "1:2:3:--4:5",
            "1:2:3:4:5 ",
            " 1:2:3:4:5",
            "1::3:4:5",
            "1:2:3:1e5:5",
            "99999999999999999999999:2:3:4:5",
        ] {
            assert_eq!(Identity::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn helper_arguments_are_parsed_strictly() {
        let id = Identity {
            dev: 1,
            ino: 2,
            size: 3,
            mtime_ns: 4,
            ctime_ns: 5,
        };
        let line = accept_command("/etc/a.new-1_1", &id, Some(&id));
        let rest = line.strip_prefix("CONFNEW_ACCEPT ").unwrap();
        assert_eq!(
            parse_accept_args(rest),
            Ok(("/etc/a.new-1_1", id, Some(id)))
        );
        let line = accept_command("/etc/a.new-1_1", &id, None);
        assert_eq!(
            parse_accept_args(line.strip_prefix("CONFNEW_ACCEPT ").unwrap()),
            Ok(("/etc/a.new-1_1", id, None))
        );
        let line = discard_command("/etc/a.new-1_1", &id);
        assert_eq!(
            parse_discard_args(line.strip_prefix("CONFNEW_DISCARD ").unwrap()),
            Ok(("/etc/a.new-1_1", id))
        );
        for bad in [
            "",
            "/etc/a.new-1_1",
            "/etc/a.new-1_1 1:2:3:4:5",
            "/etc/a.new-1_1 1:2:3:4:5 x",
            "/etc/a.new-1_1  1:2:3:4:5 -",
            "/etc/a.new-1_1 1:2:3:4:5 - ",
            "/etc/a.new-1_1 1:2:3:4:5 - extra",
            "/etc/a.new-1_1\t 1:2:3:4:5 -",
        ] {
            // A tab inside the path survives parsing so the validator refuses it.
            if bad.contains('\t') {
                let (path, _, _) = parse_accept_args(bad).unwrap();
                assert!(validate_pending_path(path, Flavor::Xbps).is_err());
            } else {
                assert!(parse_accept_args(bad).is_err(), "{bad:?}");
            }
        }
        assert!(parse_discard_args("/etc/a.new-1_1 1:2:3:4 -").is_err());
        assert!(parse_discard_args("/etc/a.new-1_1").is_err());
    }
}
