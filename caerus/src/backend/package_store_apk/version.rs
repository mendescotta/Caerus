// SPDX-License-Identifier: GPL-3.0-or-later
//! Comparing versions the way apk does.

/// Orders two APK versions the way apk-tools does: numeric components, an
/// optional letter, `_suffix[N]` (`alpha`/`beta`/`pre`/`rc` sort before the
/// release, `cvs`/`svn`/`git`/`hg`/`p` after) and `-rN`. A version apk-tools
/// would reject falls back to plain string order. Non-initial numeric components
/// use lexical order when either starts with zero, matching apk-tools.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (Some(ta), Some(tb)) = (version_tokens(a), version_tokens(b)) else {
        return a.cmp(b);
    };
    let mut ia = ta.iter();
    let mut ib = tb.iter();
    loop {
        let (x, y) = (ia.next(), ib.next());
        match (x, y) {
            (None, None) => return Ordering::Equal,
            (Some(&(kx, vx, raw_x)), Some(&(ky, vy, raw_y))) if kx == ky => {
                let order = if kx == VersionToken::Digit
                    && (raw_x.starts_with('0') || raw_y.starts_with('0'))
                {
                    raw_x.cmp(raw_y)
                } else {
                    vx.cmp(&vy)
                };
                match order {
                    Ordering::Equal => continue,
                    order => return order,
                }
            }
            _ => {
                // A pre-release suffix sorts before whatever the other side has;
                // otherwise the side that ran out, or moved to a later kind of
                // token, is the older one.
                let kx = x.map_or(VersionToken::End, |t| t.0);
                let ky = y.map_or(VersionToken::End, |t| t.0);
                if kx == VersionToken::Suffix && x.is_some_and(|t| t.1 < 0) {
                    return Ordering::Less;
                }
                if ky == VersionToken::Suffix && y.is_some_and(|t| t.1 < 0) {
                    return Ordering::Greater;
                }
                return ky.cmp(&kx);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum VersionToken {
    InitialDigit,
    Digit,
    Letter,
    Suffix,
    SuffixNo,
    Revision,
    End,
}

fn version_tokens(v: &str) -> Option<Vec<(VersionToken, i64, &str)>> {
    fn number<'a>(s: &'a [u8], i: &mut usize) -> Option<(i64, &'a str)> {
        let start = *i;
        while *i < s.len() && s[*i].is_ascii_digit() {
            *i += 1;
        }
        let raw = std::str::from_utf8(&s[start..*i]).ok()?;
        Some((raw.parse().ok()?, raw))
    }
    let s = v.as_bytes();
    let mut i = 0;
    let (initial, raw) = number(s, &mut i)?;
    let mut out = vec![(VersionToken::InitialDigit, initial, raw)];
    while i < s.len() {
        match s[i] {
            b'.' if matches!(
                out.last(),
                Some((VersionToken::InitialDigit | VersionToken::Digit, _, _))
            ) =>
            {
                i += 1;
                let (value, raw) = number(s, &mut i)?;
                out.push((VersionToken::Digit, value, raw));
            }
            c @ b'a'..=b'z'
                if matches!(
                    out.last(),
                    Some((VersionToken::InitialDigit | VersionToken::Digit, _, _))
                ) =>
            {
                i += 1;
                out.push((VersionToken::Letter, i64::from(c), ""));
            }
            b'_' => {
                i += 1;
                let start = i;
                while i < s.len() && s[i].is_ascii_lowercase() {
                    i += 1;
                }
                let rank = match &s[start..i] {
                    b"alpha" => -4,
                    b"beta" => -3,
                    b"pre" => -2,
                    b"rc" => -1,
                    b"cvs" => 1,
                    b"svn" => 2,
                    b"git" => 3,
                    b"hg" => 4,
                    b"p" => 5,
                    _ => return None,
                };
                out.push((VersionToken::Suffix, rank, ""));
                if i < s.len() && s[i].is_ascii_digit() {
                    let (value, raw) = number(s, &mut i)?;
                    out.push((VersionToken::SuffixNo, value, raw));
                }
            }
            b'-' if s.get(i + 1) == Some(&b'r') => {
                i += 2;
                let (value, raw) = number(s, &mut i)?;
                out.push((VersionToken::Revision, value, raw));
                if i != s.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(out)
}
