//! HMAC-SHA256 and HKDF-SHA256 built directly on the `sha2` primitive.
//!
//! Both constructions are thin (RFC 2104 and RFC 5869) and were the only reason
//! the `hmac` / `hkdf` crates were in the dependency tree. Folding them in here
//! removes two crates without touching the underlying hash implementation.

pub mod aes_gcm;

use sha2::{Digest, Sha256};

/// SHA-256 output length, in bytes.
pub const SHA256_LEN: usize = 32;
/// SHA-256 block size, in bytes (HMAC ipad/opad width).
const BLOCK: usize = 64;

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; SHA256_LEN] {
    let mut block = [0u8; BLOCK];
    if key.len() > BLOCK {
        let hashed = Sha256::digest(key);
        block[..SHA256_LEN].copy_from_slice(&hashed);
    } else {
        block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Sha256::new();
    let mut pad = [0u8; BLOCK];
    for (i, b) in block.iter().enumerate() {
        pad[i] = b ^ 0x36;
    }
    inner.update(pad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    for (i, b) in block.iter().enumerate() {
        pad[i] = b ^ 0x5c;
    }
    outer.update(pad);
    outer.update(inner_digest);
    outer.finalize().into()
}

/// HKDF-Extract (RFC 5869 §2.2). An empty salt is treated as 32 zero bytes.
pub fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; SHA256_LEN] {
    if salt.is_empty() {
        hmac_sha256(&[0u8; SHA256_LEN], ikm)
    } else {
        hmac_sha256(salt, ikm)
    }
}

/// HKDF-Expand (RFC 5869 §2.3).
///
/// # Panics
/// Panics when `out` is longer than 255 * 32 bytes, which the protocol never
/// requests (TLS 1.3 labels top out at 48 bytes).
pub fn hkdf_expand(prk: &[u8], info: &[u8], out: &mut [u8]) {
    assert!(
        out.len() <= 255 * SHA256_LEN,
        "HKDF output exceeds 255 blocks"
    );
    let mut previous: [u8; SHA256_LEN] = [0u8; SHA256_LEN];
    let mut filled = 0usize;
    let mut counter = 1u8;
    while filled < out.len() {
        let mut mac_input = Vec::with_capacity(previous.len() + info.len() + 1);
        if counter > 1 {
            mac_input.extend_from_slice(&previous);
        }
        mac_input.extend_from_slice(info);
        mac_input.push(counter);
        previous = hmac_sha256(prk, &mac_input);
        let take = (out.len() - filled).min(SHA256_LEN);
        out[filled..filled + take].copy_from_slice(&previous[..take]);
        filled += take;
        counter += 1;
    }
}

/// HKDF-Extract followed by HKDF-Expand.
pub fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    let prk = hkdf_extract(salt, ikm);
    hkdf_expand(&prk, info, out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.as_bytes()
            .chunks(2)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 16).unwrap())
            .collect()
    }

    /// RFC 4231, test case 2.
    #[test]
    fn hmac_rfc4231_case2() {
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            mac.to_vec(),
            hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843")
        );
    }

    /// RFC 4231, test case 1 (key shorter than the block size).
    #[test]
    fn hmac_rfc4231_case1() {
        let key = vec![0x0bu8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        assert_eq!(
            mac.to_vec(),
            hex("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7")
        );
    }

    /// RFC 4231, test case 6 (key longer than the block size).
    #[test]
    fn hmac_long_key() {
        let key = vec![0xaau8; 131];
        let mac = hmac_sha256(
            &key,
            b"Test Using Larger Than Block-Size Key - Hash Key First",
        );
        assert_eq!(
            mac.to_vec(),
            hex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54")
        );
    }

    /// RFC 5869, test case 1.
    #[test]
    fn hkdf_rfc5869_case1() {
        let ikm = vec![0x0bu8; 22];
        let salt: Vec<u8> = (0u8..=12).collect();
        let info: Vec<u8> = (0xf0u8..=0xf9).collect();
        let prk = hkdf_extract(&salt, &ikm);
        assert_eq!(
            prk.to_vec(),
            hex("077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5")
        );
        let mut okm = [0u8; 42];
        hkdf_expand(&prk, &info, &mut okm);
        assert_eq!(
            okm.to_vec(),
            hex(
                "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
            )
        );
    }

    /// RFC 5869, test case 3 (zero-length salt and info).
    #[test]
    fn hkdf_rfc5869_case3() {
        let ikm = vec![0x0bu8; 22];
        let mut okm = [0u8; 42];
        hkdf(&[], &ikm, &[], &mut okm);
        assert_eq!(
            okm.to_vec(),
            hex(
                "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
            )
        );
    }
}
