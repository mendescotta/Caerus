//! Reads a repository signing key the user picked, as the user, and prepares
//! the `APK_ADDKEY` command. The root helper never sees a path: it gets the
//! validated file name and the content inline and re-validates both.
use std::path::Path;

// The helper uses other parts of the shared validators; the GUI needs these.
#[allow(dead_code)]
#[path = "../../../shared/apk_key.rs"]
mod shared;

pub use super::apk_repo_line::RepoFormat;
pub use shared::MAX_KEY_BYTES;

/// A key that passed validation and is ready to be confirmed and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkKey {
    pub filename: String,
    content: Vec<u8>,
    /// SHA-256 of the DER public key, as `aa:bb:...`.
    pub fingerprint: String,
}

/// The one helper command that adds the repository and, if given, its key:
/// `APK_ADDREPO <v2|v3> <url> [<filename> <base64>]`.
pub fn add_repo_command(format: RepoFormat, url: &str, key: Option<&ApkKey>) -> String {
    let mut command = format!("APK_ADDREPO {} {url}", format.word());
    if let Some(key) = key {
        command.push_str(&format!(
            " {} {}",
            key.filename,
            base64_encode(&key.content)
        ));
    }
    command
}

/// Validates `content` as a PEM public key named after `path`'s file name.
pub fn parse_key(path: &Path, content: Vec<u8>) -> Result<ApkKey, String> {
    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the key file name is not valid text")?
        .to_string();
    if !shared::valid_key_filename(&filename) {
        return Err(format!(
            "\"{filename}\" is not an accepted key file name: use letters, digits, '.', '_' and \
             '-', starting with a letter or digit, ending in .rsa.pub, .pub or .pem"
        ));
    }
    let der = shared::validate_pem(&content).map_err(str::to_string)?;
    Ok(ApkKey {
        filename,
        content,
        fingerprint: fingerprint(&der),
    })
}

/// Reads the key file (at most 16 KiB) and validates it.
pub fn read_key(path: &Path) -> Result<ApkKey, String> {
    use std::io::Read;
    let mut content = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_KEY_BYTES as u64 + 1).read_to_end(&mut content))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    parse_key(path, content)
}

fn fingerprint(der: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(der);
    let hex: Vec<String> = digest.iter().map(|b| format!("{b:02x}")).collect();
    hex.join(":")
}

fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, &b)| acc | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_through_the_shared_decoder() {
        for data in [
            &b""[..],
            b"M",
            b"Ma",
            b"Man",
            b"Many",
            b"\xff\xfe\x00\x01\x02",
        ] {
            let encoded = base64_encode(data);
            if data.is_empty() {
                assert_eq!(encoded, "");
            } else {
                assert_eq!(shared::base64_decode(&encoded).as_deref(), Some(data));
            }
        }
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"M"), "TQ==");
    }

    const PEM: &[u8] = shared::tests::RSA_PEM.as_bytes();

    #[test]
    fn fingerprint_is_sha256_of_the_der_key() {
        // SHA-256("abc"), the standard test vector.
        assert_eq!(
            fingerprint(b"abc"),
            "ba:78:16:bf:8f:01:cf:ea:41:41:40:de:5d:ae:22:23:\
             b0:03:61:a3:96:17:7a:9c:b4:10:ff:61:f2:00:15:ad"
        );
    }

    #[test]
    fn key_is_validated_fingerprinted_and_encoded_for_the_helper() {
        let key = parse_key(Path::new("/home/u/repo.rsa.pub"), PEM.to_vec()).unwrap();
        assert_eq!(key.filename, "repo.rsa.pub");
        let der = shared::validate_pem(PEM).unwrap();
        assert_eq!(key.fingerprint, fingerprint(&der));
        assert_eq!(key.fingerprint.len(), 32 * 3 - 1);
        let command = add_repo_command(RepoFormat::V3, "https://h/m", Some(&key));
        let parts: Vec<&str> = command.split(' ').collect();
        assert_eq!(
            parts[..4],
            ["APK_ADDREPO", "v3", "https://h/m", "repo.rsa.pub"]
        );
        assert_eq!(shared::base64_decode(parts[4]).unwrap(), PEM);
        assert_eq!(
            add_repo_command(RepoFormat::V2, "https://h/m", None),
            "APK_ADDREPO v2 https://h/m"
        );
        // A full-size key still fits the helper's 64 KiB protocol line.
        assert!(MAX_KEY_BYTES.div_ceil(3) * 4 + 400 < 64 * 1024);
    }

    #[test]
    fn bad_names_and_content_are_rejected() {
        assert!(parse_key(Path::new("/x/key.txt"), PEM.to_vec()).is_err());
        assert!(parse_key(Path::new("/x/key.pub"), b"hello".to_vec()).is_err());
        let private = String::from_utf8_lossy(PEM).replace("PUBLIC", "PRIVATE");
        assert!(parse_key(Path::new("/x/key.pub"), private.into_bytes()).is_err());
    }
}
