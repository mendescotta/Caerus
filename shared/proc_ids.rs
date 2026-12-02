//! The calling process's user IDs, read from `/proc/self/status` rather than
//! through libc's `getuid`/`geteuid`, so neither crate needs `unsafe` (or,
//! for caerus-helper, any dependency) to learn them. Callers treat `None`
//! (no procfs, or an unparsable line) as "not trusted": it never grants
//! anything.

/// `(real, effective)` user IDs, or `None` if they can't be read.
pub fn uids() -> Option<(u32, u32)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_uids(&status)
}

/// The `Uid:` line's first two fields: real and effective.
fn parse_uids(status: &str) -> Option<(u32, u32)> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    let mut fields = line.split_whitespace().map(str::parse::<u32>);
    Some((fields.next()?.ok()?, fields.next()?.ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_real_and_effective_ids_from_the_uid_line() {
        let status =
            "Name:\tcaerus\nUmask:\t0022\nUid:\t1000\t0\t0\t0\nGid:\t1000\t1000\t1000\t1000\n";
        assert_eq!(parse_uids(status), Some((1000, 0)));
    }

    #[test]
    fn a_missing_or_malformed_uid_line_is_none() {
        assert_eq!(parse_uids("Name:\tx\n"), None);
        assert_eq!(parse_uids("Uid:\tabc\t0\n"), None);
        assert_eq!(parse_uids("Uid:\t1000\n"), None);
    }

    #[test]
    fn this_process_has_readable_ids() {
        assert!(uids().is_some());
    }
}
