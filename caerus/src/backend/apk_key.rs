// SPDX-License-Identifier: GPL-3.0-or-later
//! The key of an APK repository that the user picked. The helper gets its
//! content, not its path, and checks it again.
use caerus_core::apk::key::{self, Key};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickedKey {
    pub key: Key,
    /// SHA-256 of the key itself, as `aa:bb:...`.
    pub fingerprint: String,
}

pub fn read_key(path: &Path) -> Result<PickedKey, String> {
    let mut file = Vec::new();
    // One more byte than allowed shows that there are too many.
    let limit = u64::try_from(key::MAX_BYTES).unwrap_or(u64::MAX);
    File::open(path)
        .and_then(|source| source.take(limit + 1).read_to_end(&mut file))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if !key::is_file_name(&name) {
        return Err(format!(
            "\"{name}\" is not an accepted key file name: use letters, digits, '.', '_' and \
             '-', starting with a letter or digit, ending in .rsa.pub, .pub or .pem"
        ));
    }
    let content = key::parse(&file).map_err(|e| e.to_string())?;
    Ok(PickedKey {
        fingerprint: fingerprint(&content),
        key: Key::new(&name, file).map_err(|e| e.to_string())?,
    })
}

fn fingerprint(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    let hex: Vec<_> = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex.join(":")
}
