// SPDX-License-Identifier: GPL-3.0-or-later
//! Comparing versions the way fwupd does.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VersionMatch {
    Same,
    Different,
    /// Differs only in a way this cannot judge (hex, mixed formats).
    Unsure,
}

/// `g_ascii_strtoll(text, &end, 10)`: leading ASCII whitespace, an optional
/// sign, decimal digits (saturating); returns the value and the unparsed
/// rest. Without digits the value is 0 and the rest is the whole input.
fn ascii_strtoll(text: &str) -> (i64, &str) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while bytes
        .get(i)
        .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r'))
    {
        i += 1;
    }
    let negative = bytes.get(i) == Some(&b'-');
    if matches!(bytes.get(i), Some(b'-' | b'+')) {
        i += 1;
    }
    let digits_start = i;
    let mut value: i128 = 0;
    while let Some(d) = bytes.get(i).filter(|b| b.is_ascii_digit()) {
        value = (value * 10 + i128::from(d - b'0')).min(i128::from(i64::MAX) + 1);
        i += 1;
    }
    if i == digits_start {
        return (0, text);
    }
    let value = if negative { -value } else { value };
    (
        value.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
        &text[i..],
    )
}

/// fwupd's `fu_version_compare_char` / `_chunk` (libfwupdplugin, 2.0.20):
/// `~` sorts first, other bytes compare as signed chars.
fn chunk_order(a: &str, b: &str) -> std::cmp::Ordering {
    let key = |c: Option<&u8>| match c {
        None => (1, 0),
        Some(b'~') => (0, 0),
        Some(c) => (1, i16::from(*c as i8)),
    };
    let (a, b) = (a.as_bytes(), b.as_bytes());
    for i in 0..=a.len().min(b.len()) {
        let order = key(a.get(i)).cmp(&key(b.get(i)));
        if order != std::cmp::Ordering::Equal {
            return order;
        }
    }
    std::cmp::Ordering::Equal
}

/// Whether fwupd's `fu_version_compare_safe` (what `fwupdmgr install <id>
/// <version>` uses for every version format except plain, which is an exact
/// string match) calls the two versions equal: dot-separated segments are
/// compared as integers (so `1.2`, `1.02` and `1.+2` are equal), then any
/// trailing text per segment. A missing segment is never equal (`1.2` and
/// `1.2.0` differ).
fn fwupd_dotted_equal(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let (mut left, mut right) = (a.split('.'), b.split('.'));
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                let ((vx, tx), (vy, ty)) = (ascii_strtoll(x), ascii_strtoll(y));
                if vx != vy
                    || ((!tx.is_empty() || !ty.is_empty())
                        && chunk_order(tx, ty) != std::cmp::Ordering::Equal)
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

/// An integer version as the hex format reads it (`0x0102`, `258`): fwupd
/// turns such a version into a dotted one before comparing.
fn integer_version(v: &str) -> Option<u64> {
    if v.contains('.') {
        return None;
    }
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

/// Version equality as `fwupdmgr install <id> <version>` may see it. The
/// daemon's device version format is not known here, so `Same` means equal
/// under fwupd's own dotted comparison (a superset of the plain format's
/// exact match) or under this stricter reading: dotted numbers equal after
/// dropping leading zeros and trailing `.0` parts. `Unsure` is anything that
/// could be equal under another format (hex integers vs. dotted spellings,
/// or equal once case and separators are ignored): refused by the callers.
pub fn version_match(a: &str, b: &str) -> VersionMatch {
    if a == b || fwupd_dotted_equal(a, b) {
        return VersionMatch::Same;
    }
    let numeric = |v: &str| {
        !v.is_empty()
            && v.split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    };
    let key = |v: &str| -> Vec<String> {
        let lower = v.to_ascii_lowercase();
        let lower = lower.strip_prefix("0x").unwrap_or(&lower);
        let mut parts: Vec<String> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|p| !p.is_empty())
            .map(|p| {
                let t = p.trim_start_matches('0');
                if t.is_empty() { "0" } else { t }.to_string()
            })
            .collect();
        while parts.last().is_some_and(|p| p == "0") {
            parts.pop();
        }
        parts
    };
    let loosely_equal = key(a) == key(b);
    if numeric(a) && numeric(b) {
        return if loosely_equal {
            VersionMatch::Same
        } else {
            VersionMatch::Different
        };
    }
    // The hex format rewrites a non-dotted integer into a dotted version, so
    // it may equal a dotted spelling or another spelling of the same number.
    let may_convert = match (integer_version(a), integer_version(b)) {
        (Some(x), Some(y)) => x == y,
        (Some(_), None) => b.contains('.'),
        (None, Some(_)) => a.contains('.'),
        (None, None) => false,
    };
    if loosely_equal || may_convert {
        VersionMatch::Unsure
    } else {
        VersionMatch::Different
    }
}
