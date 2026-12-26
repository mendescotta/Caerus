// SPDX-License-Identifier: GPL-3.0-or-later
use alloc::string::String;
use alloc::vec::Vec;

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const PADDING: u8 = b'=';

pub(crate) fn encode(data: &[u8]) -> String {
    let mut text = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut bytes = [0; 4];
        bytes[1..=chunk.len()].copy_from_slice(chunk);
        let bits = u32::from_be_bytes(bytes);
        for (position, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            let [.., low] = (bits >> shift).to_be_bytes();
            let is_used = position <= chunk.len();
            let digit = ALPHABET[usize::from(low & 63)];
            text.push(char::from(if is_used { digit } else { PADDING }));
        }
    }
    text
}

/// Accepts one spelling only: padded, without spaces, unused bits zero.
pub(crate) fn decode(text: &str) -> Option<Vec<u8>> {
    let (groups, rest) = text.as_bytes().as_chunks::<4>();
    if groups.is_empty() || !rest.is_empty() {
        return None;
    }
    let mut data = Vec::with_capacity(groups.len() * 3);
    for (index, group) in groups.iter().enumerate() {
        let padding = group.iter().rev().take_while(|&&b| b == PADDING).count();
        let is_last = index + 1 == groups.len();
        if padding > 2 || (padding > 0 && !is_last) {
            return None;
        }
        let mut bits = 0;
        for &digit in &group[..4 - padding] {
            bits = (bits << 6) | u32::from(value(digit)?);
        }
        for _ in 0..padding {
            bits <<= 6;
        }
        let bytes = bits.to_be_bytes();
        let (used, unused) = bytes[1..].split_at(3 - padding);
        if unused.iter().any(|&byte| byte != 0) {
            return None;
        }
        data.extend_from_slice(used);
    }
    Some(data)
}

fn value(digit: u8) -> Option<u8> {
    match digit {
        b'A'..=b'Z' => Some(digit - b'A'),
        b'a'..=b'z' => Some(digit - b'a' + 26),
        b'0'..=b'9' => Some(digit - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
