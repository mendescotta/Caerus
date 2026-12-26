// SPDX-License-Identifier: GPL-3.0-or-later
//! Files with the public key of a repository. The helper checks them again.
use crate::{Invalid, base64, der};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Largest key file.
pub const MAX_BYTES: usize = 16 * 1024;
const MAX_NAME_BYTES: usize = 128;
const BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
const END: &str = "-----END PUBLIC KEY-----";

/// A key file that apk can use, with the name to install it under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    name: String,
    file: Vec<u8>,
}

impl Key {
    pub fn new(name: &str, file: Vec<u8>) -> Result<Self, Invalid> {
        if !is_file_name(name) {
            return Err(Invalid("invalid key file name"));
        }
        parse(&file)?;
        let name = name.into();
        Ok(Self { name, file })
    }

    /// From the arguments of a command.
    pub(crate) fn decode(name: &str, file: &str) -> Result<Self, Invalid> {
        let file = base64::decode(file).ok_or(Invalid("key content is not valid base64"))?;
        Self::new(name, file)
    }

    pub fn encode(&self) -> String {
        format!("{} {}", self.name, base64::encode(&self.file))
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn file(&self) -> &[u8] {
        &self.file
    }
}

/// Whether a file of this name can go into `/etc/apk/keys`; never a path.
pub fn is_file_name(name: &str) -> bool {
    let suffixes = [".rsa.pub", ".pub", ".pem"];
    let stem = suffixes.iter().find_map(|suffix| name.strip_suffix(suffix));
    let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    stem.is_some_and(|stem| !stem.is_empty())
        && name.len() <= MAX_NAME_BYTES
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && !name.contains("..")
        && name.bytes().all(is_plain)
}

/// Checks that a file is one PEM public key and nothing else, and returns the
/// key itself (DER).
pub fn parse(file: &[u8]) -> Result<Vec<u8>, Invalid> {
    if file.len() > MAX_BYTES {
        return Err(Invalid("key file is larger than 16 KiB"));
    }
    let is_text = |b: &u8| b.is_ascii_graphic() || b" \n\r".contains(b);
    let text = str::from_utf8(file)
        .ok()
        .filter(|_| file.iter().all(is_text))
        .ok_or(Invalid("key file must be ASCII text"))?;
    let key = base64::decode(&body(text)?).ok_or(Invalid("key file body is not valid base64"))?;
    der::check_public_key(&key)?;
    Ok(key)
}

fn body(text: &str) -> Result<String, Invalid> {
    let mut lines = text.lines().map(str::trim_end);
    if lines.next() != Some(BEGIN) {
        return Err(Invalid(
            "key file must start with -----BEGIN PUBLIC KEY-----",
        ));
    }
    let mut body = String::new();
    loop {
        match lines.next() {
            None => return Err(Invalid("key file is missing -----END PUBLIC KEY-----")),
            Some(END) => break,
            Some(line) if line.is_empty() || line.contains(' ') || line.starts_with("-----") => {
                return Err(Invalid("key file is not a single PEM public key"));
            }
            Some(line) => body.push_str(line),
        }
    }
    if lines.any(|line| !line.is_empty()) {
        return Err(Invalid("unexpected data after -----END PUBLIC KEY-----"));
    }
    Ok(body)
}
