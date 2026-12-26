// SPDX-License-Identifier: GPL-3.0-or-later
//! Just enough DER to tell whether something is a public key that apk can use.
use crate::Invalid;

const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OBJECT_ID: u8 = 0x06;
const SEQUENCE: u8 = 0x30;
const NULL: [u8; 2] = [0x05, 0x00];

const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// P-256, P-384 and P-521, each with the length of an uncompressed point.
const CURVES: [(&[u8], usize); 3] = [
    (&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07], 65),
    (&[0x2b, 0x81, 0x04, 0x00, 0x22], 97),
    (&[0x2b, 0x81, 0x04, 0x00, 0x23], 133),
];
const UNCOMPRESSED: u8 = 0x04;
const MIN_RSA_BITS: usize = 2048;

const MALFORMED: Invalid = Invalid("key file is not a valid public key (SubjectPublicKeyInfo)");
const UNSUPPORTED: Invalid =
    Invalid("key algorithm is not supported (RSA of 2048+ bits or EC P-256/384/521 only)");
const BAD_RSA: Invalid = Invalid("RSA key data is malformed or shorter than 2048 bits");
const BAD_EC: Invalid = Invalid("EC key data is not an uncompressed point on its curve size");

/// Checks a whole `SubjectPublicKeyInfo`. Only algorithms that apk-tools 3
/// verifies are accepted; Ed25519 is not among them.
pub(crate) fn check_public_key(der: &[u8]) -> Result<(), Invalid> {
    let info = whole(SEQUENCE, der).ok_or(MALFORMED)?;
    let (algorithm, rest) = element(SEQUENCE, info).ok_or(MALFORMED)?;
    let bits = whole(BIT_STRING, rest).ok_or(MALFORMED)?;
    // The first octet counts unused bits.
    let Some((0, key)) = bits.split_first() else {
        return Err(MALFORMED);
    };
    let (id, parameters) = element(OBJECT_ID, algorithm).ok_or(MALFORMED)?;
    match id {
        RSA if parameters != NULL => Err(MALFORMED),
        RSA => is_rsa_key(key).then_some(()).ok_or(BAD_RSA),
        EC => check_point(parameters, key),
        _ => Err(UNSUPPORTED),
    }
}

fn check_point(parameters: &[u8], key: &[u8]) -> Result<(), Invalid> {
    let curve = whole(OBJECT_ID, parameters).ok_or(MALFORMED)?;
    let known = CURVES.iter().find(|(id, _)| *id == curve);
    let (_, length) = known.ok_or(UNSUPPORTED)?;
    let is_point = key.len() == *length && key.starts_with(&[UNCOMPRESSED]);
    is_point.then_some(()).ok_or(BAD_EC)
}

/// The modulus and the exponent, both odd and large enough.
fn is_rsa_key(key: &[u8]) -> bool {
    let numbers = || {
        let (modulus, rest) = element(INTEGER, whole(SEQUENCE, key)?)?;
        Some((magnitude(modulus)?, magnitude(whole(INTEGER, rest)?)?))
    };
    let Some((modulus, exponent)) = numbers() else {
        return false;
    };
    let is_odd = |number: &[u8]| number.last().is_some_and(|byte| byte & 1 == 1);
    is_odd(modulus) && is_odd(exponent) && bits(modulus) >= MIN_RSA_BITS && exponent != [1]
}

fn bits(number: &[u8]) -> usize {
    let zeros = number
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |bit| byte >> bit & 1));
    number.len() * 8 - zeros.take_while(|&bit| bit == 0).count()
}

/// A positive number without its sign octet, which must not be superfluous.
fn magnitude(content: &[u8]) -> Option<&[u8]> {
    match content {
        [0] => Some(&[]),
        [0, next, ..] => (next & 0x80 != 0).then(|| &content[1..]),
        [first, ..] => (first & 0x80 == 0).then_some(content),
        [] => None,
    }
}

/// The content of an element with nothing after it.
fn whole(tag: u8, data: &[u8]) -> Option<&[u8]> {
    match element(tag, data)? {
        (content, []) => Some(content),
        _ => None,
    }
}

/// The content of the first element, and what follows it. Lengths must be
/// written in the shortest way.
fn element(tag: u8, data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&found, data) = data.split_first()?;
    let (&first, data) = data.split_first()?;
    if found != tag {
        return None;
    }
    if first < 0x80 {
        return data.split_at_checked(usize::from(first));
    }
    let count = usize::from(first & 0x7f);
    if !(1..=3).contains(&count) {
        return None;
    }
    let (octets, data) = data.split_at_checked(count)?;
    let length = octets
        .iter()
        .fold(0, |length, &octet| (length << 8) | usize::from(octet));
    let is_shortest = length >= 0x80 && octets.first() != Some(&0);
    if is_shortest {
        data.split_at_checked(length)
    } else {
        None
    }
}
