//! APK repository signing keys: filename, base64 and PEM validation.
//!
//! Shared by the GUI (which reads the key the user picked and shows its
//! fingerprint) and the root helper (`APK_ADDKEY`, which re-validates
//! everything it is handed). Pure functions, no I/O, no crates.

/// Largest accepted key file, before base64.
pub const MAX_KEY_BYTES: usize = 16 * 1024;
/// Longest accepted key file name.
pub const MAX_FILENAME_LEN: usize = 128;

const PEM_BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
const PEM_END: &str = "-----END PUBLIC KEY-----";

/// `[A-Za-z0-9][A-Za-z0-9._-]*` ending in `.rsa.pub`, `.pub` or `.pem`, at
/// most 128 bytes. The suffix is not part of the stem, so `.pub` alone and
/// names with a path separator or `..` segment never pass.
pub fn valid_key_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_FILENAME_LEN {
        return false;
    }
    let Some(stem) = [".rsa.pub", ".pub", ".pem"]
        .iter()
        .find_map(|suffix| name.strip_suffix(suffix))
    else {
        return false;
    };
    let bytes = name.as_bytes();
    bytes[0].is_ascii_alphanumeric()
        && !stem.is_empty()
        && !name.contains("..")
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn base64_value(byte: u8) -> Option<u8> {
    Some(match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

/// Strict standard-alphabet base64 with padding and no whitespace.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() & 3 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let last = bytes.len() / 4 - 1;
    for (i, quad) in bytes.chunks(4).enumerate() {
        let padding = quad.iter().rev().take_while(|&&b| b == b'=').count();
        if padding > 2 || (padding > 0 && i != last) {
            return None;
        }
        let mut acc = 0u32;
        for &b in &quad[..4 - padding] {
            acc = (acc << 6) | u32::from(base64_value(b)?);
        }
        acc <<= 6 * padding as u32;
        // The unused low bits must be zero, so every value has one encoding.
        if padding > 0 && acc & ((1 << (8 * padding)) - 1) != 0 {
            return None;
        }
        let triple = acc.to_be_bytes();
        out.extend_from_slice(&triple[1..4 - padding]);
    }
    Some(out)
}

/// DER content octets of the key algorithm OIDs. apk-tools 3 verifies with
/// `EVP_DigestVerifyInit/Update/Final` and SHA-512/SHA-256 digests
/// (crypto_openssl.c, v3.0.0), i.e. RSA and ECDSA; Ed25519 (one-shot only in
/// OpenSSL) cannot be used, so it is not accepted.
const OID_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const OID_EC: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// Named curves and their uncompressed point length (0x04 || X || Y).
const CURVES: [(&[u8], usize); 3] = [
    // prime256v1
    (&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07], 65),
    // secp384r1
    (&[0x2b, 0x81, 0x04, 0x00, 0x22], 97),
    // secp521r1
    (&[0x2b, 0x81, 0x04, 0x00, 0x23], 133),
];
const MIN_RSA_BITS: usize = 2048;

/// Reads one definite-length DER element: `(tag, content, rest)`. Lengths
/// must be minimal (long form only when >= 128) and fit the buffer.
fn der_element(buf: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, buf) = buf.split_first()?;
    let (&first, buf) = buf.split_first()?;
    let (len, buf) = if first < 0x80 {
        (usize::from(first), buf)
    } else {
        let count = usize::from(first & 0x7f);
        if count == 0 || count > 3 || buf.len() < count || buf[0] == 0 {
            return None;
        }
        let len = buf[..count]
            .iter()
            .fold(0usize, |acc, &b| (acc << 8) | usize::from(b));
        if len < 0x80 {
            return None;
        }
        (len, &buf[count..])
    };
    (len <= buf.len()).then(|| (tag, &buf[..len], &buf[len..]))
}

/// A positive, minimally encoded DER INTEGER: `(magnitude bytes without the
/// sign pad, bit length)`.
fn der_uint(buf: &[u8]) -> Option<(&[u8], usize)> {
    let (tag, content, rest) = der_element(buf)?;
    if tag != 0x02 || !rest.is_empty() || content.is_empty() || content[0] & 0x80 != 0 {
        return None;
    }
    let magnitude = if content[0] == 0 {
        // A pad byte is only allowed to keep a high bit from reading as sign.
        if content.len() > 1 && content[1] & 0x80 == 0 {
            return None;
        }
        &content[1..]
    } else {
        content
    };
    let bits = magnitude
        .first()
        .map_or(0, |&b| magnitude.len() * 8 - b.leading_zeros() as usize);
    Some((magnitude, bits))
}

/// `RSAPublicKey ::= SEQUENCE { n INTEGER, e INTEGER }`: n odd and >= 2048
/// bits, e odd and >= 3.
fn validate_rsa_key(key: &[u8]) -> bool {
    let Some((0x30, body, [])) = der_element(key) else {
        return false;
    };
    let Some((0x02, _, after_n)) = der_element(body) else {
        return false;
    };
    let n_len = body.len() - after_n.len();
    let (Some((n, n_bits)), Some((e, _))) = (der_uint(&body[..n_len]), der_uint(after_n)) else {
        return false;
    };
    let odd = |v: &[u8]| v.last().is_some_and(|b| b & 1 == 1);
    n_bits >= MIN_RSA_BITS && odd(n) && odd(e) && !(e.len() == 1 && e[0] < 3)
}

/// Strictly checks that `der` is exactly one SubjectPublicKeyInfo:
/// `SEQUENCE { SEQUENCE { OID, [params] }, BIT STRING }` with no trailing
/// bytes, and that the key data matches its algorithm: an RSA public key of
/// at least 2048 bits (NULL parameters), or an uncompressed point on
/// prime256v1, secp384r1 or secp521r1 (named-curve parameters).
pub fn validate_spki(der: &[u8]) -> Result<(), &'static str> {
    const BAD: &str = "key file is not a valid public key (SubjectPublicKeyInfo)";
    const UNSUPPORTED: &str =
        "key algorithm is not supported (RSA of 2048+ bits or EC P-256/384/521 only)";
    let (tag, spki, rest) = der_element(der).ok_or(BAD)?;
    if tag != 0x30 || !rest.is_empty() {
        return Err(BAD);
    }
    let (tag, algorithm, rest) = der_element(spki).ok_or(BAD)?;
    if tag != 0x30 {
        return Err(BAD);
    }
    let (tag, bits, rest) = der_element(rest).ok_or(BAD)?;
    // BIT STRING: a zero "unused bits" octet and at least one key byte.
    if tag != 0x03 || !rest.is_empty() || bits.len() < 2 || bits[0] != 0 {
        return Err(BAD);
    }
    let key = &bits[1..];
    let (tag, oid, params) = der_element(algorithm).ok_or(BAD)?;
    if tag != 0x06 {
        return Err(BAD);
    }
    if oid == OID_RSA {
        if params != [0x05, 0x00] {
            return Err(BAD);
        }
        if !validate_rsa_key(key) {
            return Err("RSA key data is malformed or shorter than 2048 bits");
        }
        Ok(())
    } else if oid == OID_EC {
        let Some((0x06, curve, [])) = der_element(params) else {
            return Err(BAD);
        };
        let Some(&(_, point_len)) = CURVES.iter().find(|(known, _)| *known == curve) else {
            return Err(UNSUPPORTED);
        };
        if key.len() != point_len || key[0] != 0x04 {
            return Err("EC key data is not an uncompressed point on its curve size");
        }
        Ok(())
    } else {
        Err(UNSUPPORTED)
    }
}

/// Checks `content` is exactly one PEM `PUBLIC KEY` block (at most 16 KiB,
/// ASCII text, LF or CRLF line ends, nothing before or after it) whose body
/// is base64 of a valid SubjectPublicKeyInfo, and returns the DER bytes.
pub fn validate_pem(content: &[u8]) -> Result<Vec<u8>, &'static str> {
    if content.len() > MAX_KEY_BYTES {
        return Err("key file is larger than 16 KiB");
    }
    if !content
        .iter()
        .all(|&b| b.is_ascii_graphic() || matches!(b, b' ' | b'\n' | b'\r'))
    {
        return Err("key file must be ASCII text");
    }
    let text = std::str::from_utf8(content).map_err(|_| "key file must be ASCII text")?;
    let mut lines = text.lines().map(str::trim_end);
    if lines.next() != Some(PEM_BEGIN) {
        return Err("key file must start with -----BEGIN PUBLIC KEY-----");
    }
    let mut body = String::new();
    let mut ended = false;
    for line in lines {
        if ended {
            if line.is_empty() {
                continue;
            }
            return Err("unexpected data after -----END PUBLIC KEY-----");
        }
        if line == PEM_END {
            ended = true;
        } else if line.is_empty() || line.contains(' ') || line.starts_with("-----") {
            return Err("key file is not a single PEM public key");
        } else {
            body.push_str(line);
        }
    }
    if !ended {
        return Err("key file is missing -----END PUBLIC KEY-----");
    }
    let der = base64_decode(&body).ok_or("key file body is not valid base64")?;
    validate_spki(&der)?;
    Ok(der)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Real keys from `openssl genpkey` / `openssl pkey -pubout`.
    pub(crate) const RSA_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAqpJ08MtgoOM1NBisVknY\nbl/mjpH4ikw6ro+EIfK4bLK6leoJghzyVnVmIsPa9CPH2PC83qKn7jVjn8QZRLRn\nJnYA9tYzU6+NB1yuPyk8Vw6eOSWi1GukWAqZWAeIbSJtaUT1w0dU98QPwO6E0xdY\ncn/1kkN17BaSnlWCUGw4Ta8UqfL/C+8Fo3WD2F3loX3tHEus82OYGLfON4KhMHSU\n0yYLFPDpvja8GCmlP/ACu7/f9Gmaq+z+KsPKWdzO0J90oN3hxk6Ta1QSLvLGhO8G\nL3uQoM1jIGUfxLeE6d7sUGnbswz202Bzm5F+Pbnyb9pNFwqIUCiVTuttzUWPUz+A\n+QIDAQAB\n-----END PUBLIC KEY-----\n";
    const RSA1024_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQC25UBgZNw2ct7vqAtqOzGvCU7S\n4Zjr3bauHQQ9G4W9O+h11udLSRa+1eHlvvUXk/dZWy7hNYVegtGPhKTWpqLh43FD\nlLfxQY1dd7GlNDVcLIDTslYfPoBJLz9z/OBl0MDLvzb84X6vWRDTnaDjta0/6x3U\n5OT4BpdiI16dzMRkjwIDAQAB\n-----END PUBLIC KEY-----\n";
    const ED_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAfFhwwnm9lC1cU7sP1qt7kx1AGtyXy/wZ9GzDOaynBq8=\n-----END PUBLIC KEY-----\n";
    pub(crate) const EC256_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEQugwCr4YduGmXM3hQPcbqLhQqSQ2\nnKmxX/9IBIBZfqngwaWxGXtFp4jrumgrrMK2KoR0VVP3LvyZCJ69lxKXeg==\n-----END PUBLIC KEY-----\n";
    const EC384_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEzSSebZdocB5J00/Sloq6GPLozPru2M1X\nuHw/SYWJdqUbyGOCPpgvTmALW3opnl+kJxiV6BzA1haAgsufxNL0ltgehrh0n+/U\n2ufhRndmTI/O9dAAAOgPOMkqOzl53VrN\n-----END PUBLIC KEY-----\n";
    const EC521_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMIGbMBAGByqGSM49AgEGBSuBBAAjA4GGAAQBozXtRd8YZ2PPh0xgvfcGO6qUadtG\nlRC1w9hMt0fjrgG3Ih+WEIKmkrhsjFZNwd3Y3CwMWOCXGmxvz1D/4KPJ1XMBb5Np\nZGERk/IGe3rNdtsCiRmpeaw1SdxRroHHi1jZ+eVj5QgHqzx8DXrkklZDLVs0ELAU\n0M9s7WHCYPnm9QW3DmI=\n-----END PUBLIC KEY-----\n";
    const K1_PEM: &str = "-----BEGIN PUBLIC KEY-----\nMFYwEAYHKoZIzj0CAQYFK4EEAAoDQgAEojcfY/zt1OB31DzbEP9GoHDPSzzrWEGA\n6nityGTHa7JRStjQ7oIbtDCtqpVQu+DuYrR49SKO2l2Es4G4WRMg2A==\n-----END PUBLIC KEY-----\n";
    const KEY: &str = RSA_PEM;

    fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if content.len() < 0x80 {
            out.push(content.len() as u8);
        } else if content.len() < 0x100 {
            out.extend_from_slice(&[0x81, content.len() as u8]);
        } else {
            out.extend_from_slice(&[0x82, (content.len() >> 8) as u8, content.len() as u8]);
        }
        out.extend_from_slice(content);
        out
    }

    /// An SPKI with a valid outer structure around arbitrary key data.
    fn spki(algorithm: &[u8], key: &[u8]) -> Vec<u8> {
        let mut bits = vec![0];
        bits.extend_from_slice(key);
        let mut body = tlv(0x30, algorithm);
        body.extend(tlv(0x03, &bits));
        tlv(0x30, &body)
    }

    fn rsa_algorithm() -> Vec<u8> {
        let mut a = tlv(0x06, OID_RSA);
        a.extend_from_slice(&[0x05, 0x00]);
        a
    }

    fn rsa_key(n: &[u8], e: &[u8]) -> Vec<u8> {
        let mut body = tlv(0x02, n);
        body.extend(tlv(0x02, e));
        tlv(0x30, &body)
    }

    fn modulus(bits: usize) -> Vec<u8> {
        // 0x00 pad + top bit set + odd.
        let mut n = vec![0u8];
        n.extend(std::iter::repeat_n(0xff, bits / 8));
        n
    }
    #[test]
    fn filenames() {
        for ok in ["a.rsa.pub", "my-repo_1.2.pub", "K.pem", "0x.rsa.pub"] {
            assert!(valid_key_filename(ok), "{ok}");
        }
        let long_ok = format!("{}.pub", "a".repeat(MAX_FILENAME_LEN - 4));
        assert!(valid_key_filename(&long_ok));
        let too_long = format!("{}.pub", "a".repeat(MAX_FILENAME_LEN - 3));
        for bad in [
            "",
            ".pub",
            "a",
            "a.txt",
            "a.rsa.pub.bak",
            "-a.pub",
            ".a.pub",
            "_a.pub",
            "../a.pub",
            "dir/a.pub",
            "a..b.pub",
            "a b.pub",
            "a\n.pub",
            "é.pub",
            "a.pub\0",
            too_long.as_str(),
        ] {
            assert!(!valid_key_filename(bad), "{bad:?}");
        }
    }

    #[test]
    fn base64_decodes_strictly() {
        assert_eq!(base64_decode("TWFu"), Some(b"Man".to_vec()));
        assert_eq!(base64_decode("TWE="), Some(b"Ma".to_vec()));
        assert_eq!(base64_decode("TQ=="), Some(b"M".to_vec()));
        for bad in [
            "", "TWF", "TWFu\n", "TW=u", "T===", "=WFu", "TWE=TWFu", "TQ=A", "TWF*", "TR==",
            "TWF=", "TWFu ",
        ] {
            assert_eq!(base64_decode(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn pem_accepts_one_public_key_block() {
        assert!(validate_pem(KEY.as_bytes()).is_ok());
        assert!(validate_pem(KEY.replace('\n', "\r\n").as_bytes()).is_ok());
        assert!(validate_pem(KEY.trim_end().as_bytes()).is_ok());
        let wrapped = KEY.replace("MIIB", "MIIB\n");
        assert!(validate_pem(wrapped.as_bytes()).is_ok());
    }

    #[test]
    fn real_rsa_and_ec_keys_are_accepted_and_others_are_not() {
        for pem in [RSA_PEM, EC256_PEM, EC384_PEM, EC521_PEM] {
            assert!(validate_pem(pem.as_bytes()).is_ok(), "{pem}");
        }
        // Too short, a curve apk does not use, and Ed25519 (apk cannot verify).
        for pem in [RSA1024_PEM, K1_PEM, ED_PEM] {
            assert!(validate_pem(pem.as_bytes()).is_err(), "{pem}");
        }
    }

    fn der(pem: &str) -> Vec<u8> {
        validate_pem(pem.as_bytes()).unwrap()
    }

    #[test]
    fn spki_must_be_exact_der() {
        let good = der(EC256_PEM);
        assert!(validate_spki(&good).is_ok());
        let mut trailing = good.clone();
        trailing.push(0);
        assert!(validate_spki(&trailing).is_err());
        assert!(validate_spki(&good[..good.len() - 1]).is_err());
        let mut wrong_tag = good.clone();
        wrong_tag[0] = 0x31;
        assert!(validate_spki(&wrong_tag).is_err());
        let mut long_form = vec![0x30, 0x81, good[1]];
        long_form.extend_from_slice(&good[2..]);
        assert!(validate_spki(&long_form).is_err());
        let mut unused = good.clone();
        let bit = good.len() - 66;
        unused[bit] = 1;
        assert!(validate_spki(&unused).is_err());
        let rsa = der(RSA_PEM);
        let mut no_null = rsa.clone();
        no_null[17] = 0x04;
        assert!(validate_spki(&no_null).is_err());
        for junk in [
            &b""[..],
            b"\x30",
            b"\x30\x00",
            b"hello world",
            b"\x30\x03\x30\x01\x00",
        ] {
            assert!(validate_spki(junk).is_err(), "{junk:?}");
        }
    }

    #[test]
    fn rsa_key_data_is_validated_not_just_the_outer_der() {
        let alg = rsa_algorithm();
        let n = modulus(2048);
        assert!(validate_spki(&spki(&alg, &rsa_key(&n, &[0x01, 0x00, 0x01]))).is_ok());
        let bad: Vec<(&str, Vec<u8>)> = vec![
            ("one-byte payload", vec![0x00]),
            ("empty payload", vec![]),
            ("not a sequence", tlv(0x04, &[1, 2, 3])),
            ("short modulus", rsa_key(&modulus(1024), &[1, 0, 1])),
            ("even exponent", rsa_key(&n, &[0x02])),
            ("exponent 1", rsa_key(&n, &[0x01])),
            ("exponent 0", rsa_key(&n, &[0x00])),
            ("negative modulus", rsa_key(&n[1..], &[1, 0, 1])),
            ("negative exponent", rsa_key(&n, &[0x81])),
            ("padded exponent", rsa_key(&n, &[0x00, 0x03])),
            ("even modulus", {
                let mut even = n.clone();
                *even.last_mut().unwrap() = 0xfe;
                rsa_key(&even, &[1, 0, 1])
            }),
            ("missing exponent", tlv(0x30, &tlv(0x02, &n))),
            ("trailing integer", {
                let mut body = tlv(0x02, &n);
                body.extend(tlv(0x02, &[3]));
                body.extend(tlv(0x02, &[3]));
                tlv(0x30, &body)
            }),
            ("trailing byte", {
                let mut k = rsa_key(&n, &[3]);
                k.push(0);
                k
            }),
        ];
        for (what, key) in bad {
            assert!(validate_spki(&spki(&alg, &key)).is_err(), "{what}");
        }
    }

    #[test]
    fn ec_key_data_is_validated_not_just_the_outer_der() {
        let alg = |curve: &[u8]| {
            let mut a = tlv(0x06, OID_EC);
            a.extend(tlv(0x06, curve));
            a
        };
        let (p256, p384, p521) = (CURVES[0].0, CURVES[1].0, CURVES[2].0);
        let point = |len: usize, first: u8| {
            let mut p = vec![first];
            p.extend(std::iter::repeat_n(7, len - 1));
            p
        };
        assert!(validate_spki(&spki(&alg(p256), &point(65, 4))).is_ok());
        assert!(validate_spki(&spki(&alg(p384), &point(97, 4))).is_ok());
        assert!(validate_spki(&spki(&alg(p521), &point(133, 4))).is_ok());
        for (what, bytes) in [
            ("compressed point", spki(&alg(p256), &point(33, 2))),
            ("wrong prefix", spki(&alg(p256), &point(65, 6))),
            ("p384 size on p256", spki(&alg(p256), &point(97, 4))),
            ("p256 size on p521", spki(&alg(p521), &point(65, 4))),
            ("one byte", spki(&alg(p256), &[4])),
            (
                "unknown curve",
                spki(&alg(&[0x2b, 0x81, 0x04, 0x00, 0x0a]), &point(65, 4)),
            ),
        ] {
            assert!(validate_spki(&bytes).is_err(), "{what}");
        }
    }

    #[test]
    fn plain_text_in_a_pem_block_is_rejected() {
        let fake = "-----BEGIN PUBLIC KEY-----\naGVsbG8gd29ybGQ=\n-----END PUBLIC KEY-----\n";
        assert!(validate_pem(fake.as_bytes()).is_err());
    }

    #[test]
    fn pem_rejects_everything_else() {
        let big = format!("{PEM_BEGIN}\n{}\n{PEM_END}\n", "A".repeat(MAX_KEY_BYTES));
        for bad in [
            String::new(),
            "junk\n".to_string() + KEY,
            KEY.to_string() + "extra\n",
            KEY.to_string() + KEY,
            KEY.replace("PUBLIC KEY", "PRIVATE KEY"),
            KEY.replace("-----END PUBLIC KEY-----\n", ""),
            KEY.replace("MIIB", "MF*w"),
            KEY.replace("MIIB", "MF ww"),
            KEY.replace("MIIB", "MFw\u{e9}"),
            KEY.replace("MIIB", "MF\0w"),
            KEY.replace("MIIB", "MF\tw"),
            format!("{PEM_BEGIN}\n{PEM_END}\n"),
            big,
        ] {
            assert!(validate_pem(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
