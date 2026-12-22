//! RSA key generation, persistence and ADB public-key formatting.
//!
//! The RSA key is persisted as PKCS#8 PEM (we reuse rsa's own pkcs1/pkcs8
//! encoders rather than hand-rolling a component format). The public key is
//! exported in the ADB wire format: `base64(android_pubkey) <user>@<host>`, where
//! `android_pubkey` is the 524-byte mincrypt structure (not PKCS#1 DER).
//!
//! A legacy hex-component format (`n=/e=/d=/p=/q=`) from earlier adb-rs builds
//! is still accepted on load so an existing on-disk key keeps working.

use crate::error::{Context, Result};
use crypto_bigint::BoxedUint;
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;

use crate::utils;

/// Create a directory with owner-only permissions on Unix (0700).
/// On Windows the default ACL is used; failures are non-fatal (best effort),
/// matching the previous behaviour.
#[cfg(unix)]
fn create_private_dir(path: &std::path::Path) {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    let _ = builder.create(path);
}

#[cfg(not(unix))]
fn create_private_dir(path: &std::path::Path) {
    let _ = std::fs::create_dir_all(path);
}

/// Write the private key with owner-only permissions on Unix (0600).
/// A pre-existing key file with loose permissions is tightened on write too.
#[cfg(unix)]
fn write_private_file(path: &std::path::Path, text: String) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true).mode(0o600);
    let mut file = opts.open(path).context("open adb key for writing")?;
    file.write_all(text.as_bytes()).context("write adb key")?;
    Ok(())
}

#[cfg(not(unix))]
fn write_private_file(path: &std::path::Path, text: String) -> Result<()> {
    std::fs::write(path, text).context("write adb key")
}

/// In-memory ADB authentication material.
pub struct AuthKey {
    pub private: RsaPrivateKey,
    pub public: RsaPublicKey,
    /// ADB-format public key string sent during AUTH (RSAPUBLICKEY).
    pub public_key_string: String,
}

impl AuthKey {
    /// Generate a fresh 2048-bit RSA key pair.
    pub fn generate() -> Result<Self> {
        let mut rng = rand::rng();
        let private = RsaPrivateKey::new(&mut rng, 2048).context("failed to generate RSA key")?;
        let public = RsaPublicKey::from(&private);
        let public_key_string = build_public_key_string(&public)?;
        Ok(Self {
            private,
            public,
            public_key_string,
        })
    }

    /// Load the key to use for ADB authentication.
    ///
    /// Priority: (1) reuse Google's existing `adb` key read-only if present
    /// (so already-authorized devices keep working with no on-device prompt and
    /// without us ever writing to `~/.android/adbkey`); (2) otherwise load or
    /// generate our own isolated key under [`crate::utils::adb_key_path`].
    pub fn load_or_generate(path: &std::path::Path) -> Result<Self> {
        if let Some(k) = try_load_real_adb_key() {
            return Ok(k);
        }
        if path.exists() {
            let text = std::fs::read_to_string(path).context("read adb key")?;
            let private =
                parse_key_file(&text).context("parse adb key (PKCS#8/PKCS#1 PEM or legacy hex)")?;
            let public = RsaPublicKey::from(&private);
            let public_key_string = build_public_key_string(&public)?;
            Ok(Self {
                private,
                public,
                public_key_string,
            })
        } else {
            let key = Self::generate()?;
            if let Some(parent) = path.parent() {
                create_private_dir(parent);
            }
            let text = serialize_key_file(&key.private);
            write_private_file(path, text)?;
            Ok(key)
        }
    }

    /// Generate a new key pair and persist it: `path` holds the private key (PKCS#8 PEM) and
    /// `path.pub` the ADB public key format (base64 + comment), matching official `adb keygen`.
    pub fn generate_to(path: &std::path::Path) -> Result<Self> {
        let key = Self::generate()?;
        if let Some(parent) = path.parent() {
            create_private_dir(parent);
        }
        write_private_file(path, serialize_key_file(&key.private))?;
        let pub_path = path.with_extension("pub");
        let mut pub_text = key.public_key_string.clone();
        if !pub_text.ends_with('\n') {
            pub_text.push('\n');
        }
        std::fs::write(&pub_path, pub_text).context("write adb public key")?;
        Ok(key)
    }

    /// Sign an ADB auth token exactly like BoringSSL's `RSA_sign(NID_sha1, token, 20, ...)`.
    ///
    /// BoringSSL's `RSA_sign`/`RSA_verify` treat the input as an **already-computed
    /// digest**: they wrap `SHA1 DigestInfo || input` in PKCS#1 v1.5 padding without
    /// hashing it again. Android's `adbd_auth_verify` passes the raw 20-byte token,
    /// so the signature block is `00 01 FF…FF 00 3021300906052b0e03021a05000414 || token`
    /// (NOT `SHA1(token)`). Using a normal `SigningKey<Sha1>` hashes the token first,
    /// which real adbd rejects; the official adb.exe signature confirms the raw form.
    pub fn sign_token(&self, token: &[u8]) -> Result<Vec<u8>> {
        if token.len() != 20 {
            crate::bail!("ADB auth token must be 20 bytes (got {})", token.len());
        }
        // `Pkcs1v15Sign::new::<Sha1>()` checks `hash_len == 20` and prefixes the
        // SHA-1 DigestInfo, while `RsaPrivateKey::sign` treats `token` as the digest.
        let padding = Pkcs1v15Sign::new::<Sha1>();
        self.private
            .sign_with_rng(&mut rand::rng(), padding, token)
            .context("ADB token signature failed")
    }
}

fn build_public_key_string(public: &RsaPublicKey) -> Result<String> {
    let encoded = android_pubkey_encode(public)?;
    let b64 = base64_encode(&encoded);
    Ok(format!("{} {}", b64, utils::host_tag()))
}

/// Encode a 2048-bit RSA public key in AOSP mincrypt `RSAPublicKey` layout:
/// `len: u32`, `n0inv: u32`, `n[64]`, `rr[64]`, `exponent: u32`.
/// Multi-byte words and the two big-integer arrays are little-endian.
fn android_pubkey_encode(public: &RsaPublicKey) -> Result<Vec<u8>> {
    const WORDS: u32 = 64;
    const MODULUS_BYTES: usize = 256;
    const MODULUS_BITS: u32 = MODULUS_BYTES as u32 * 8;

    let n = public.n().as_ref();
    let n_le = n.to_le_bytes();
    if n_le.len() != MODULUS_BYTES {
        crate::bail!(
            "ADB authentication requires a 2048-bit RSA key (modulus is {} bytes)",
            n_le.len()
        );
    }

    // n0inv = -n^(-1) mod 2^32. Newton iteration doubles the number of
    // correct low bits each round: 1 -> 2 -> 4 -> 8 -> 16 -> 32.
    let n0 = u32::from_le_bytes(n_le[0..4].try_into().unwrap());
    let mut inverse = 1u32;
    for _ in 0..5 {
        inverse = inverse.wrapping_mul(2u32.wrapping_sub(n0.wrapping_mul(inverse)));
    }
    let n0inv = inverse.wrapping_neg();

    // rr = R^2 mod n, with R = 2^2048. A 4097-bit allocation leaves room for
    // the bit at position 4096 while retaining fixed-precision arithmetic.
    let r_squared = BoxedUint::one_with_precision(MODULUS_BITS * 2 + 1).shl(MODULUS_BITS * 2);
    let rr = r_squared.rem_vartime(public.n()).to_le_bytes();
    if rr.len() != MODULUS_BYTES {
        crate::bail!("failed to encode Montgomery R^2 for ADB public key");
    }

    let e_bytes = public.e().to_be_bytes_trimmed_vartime();
    if e_bytes.is_empty() || e_bytes.len() > 4 {
        crate::bail!("ADB RSA public exponent does not fit in u32");
    }
    let exponent = e_bytes
        .iter()
        .fold(0u32, |value, byte| (value << 8) | u32::from(*byte));

    let mut out = Vec::with_capacity(4 + 4 + MODULUS_BYTES * 2 + 4);
    out.extend_from_slice(&WORDS.to_le_bytes());
    out.extend_from_slice(&n0inv.to_le_bytes());
    out.extend_from_slice(&n_le);
    out.extend_from_slice(&rr);
    out.extend_from_slice(&exponent.to_le_bytes());
    Ok(out)
}

/// Attempt to load Google's existing `adb` key for signing, without writing to
/// or modifying it. Supports both PKCS#8 (`BEGIN PRIVATE KEY`) and PKCS#1
/// (`BEGIN RSA PRIVATE KEY`) PEM, as emitted by various `adb` versions.
fn try_load_real_adb_key() -> Option<AuthKey> {
    let text = std::fs::read_to_string(utils::real_adb_key_path()).ok()?;
    let private = RsaPrivateKey::from_pkcs8_pem(&text)
        .or_else(|_| RsaPrivateKey::from_pkcs1_pem(&text))
        .ok()?;
    let public = RsaPublicKey::from(&private);
    let public_key_string = build_public_key_string(&public).ok()?;
    Some(AuthKey {
        private,
        public,
        public_key_string,
    })
}

fn serialize_key_file(key: &RsaPrivateKey) -> String {
    key.to_pkcs8_pem(pkcs8::LineEnding::LF)
        .expect("encode private key to PKCS#8 PEM")
        .to_string()
}

/// Parse our own key file. Accepts PKCS#8 PEM, PKCS#1 PEM, and the legacy
/// hex-component format written by older adb-rs builds.
fn parse_key_file(text: &str) -> Result<RsaPrivateKey> {
    if let Ok(k) = RsaPrivateKey::from_pkcs8_pem(text) {
        return Ok(k);
    }
    if let Ok(k) = RsaPrivateKey::from_pkcs1_pem(text) {
        return Ok(k);
    }
    parse_legacy_hex(text)
}

/// Reconstruct a key from the legacy `n=/e=/d=/p=/q=` hex format.
fn parse_legacy_hex(text: &str) -> Result<RsaPrivateKey> {
    use crypto_bigint::BoxedUint;
    let mut fields: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            fields.insert(k.trim(), v.trim());
        }
    }
    let get = |k: &str| -> Result<BoxedUint> {
        let v = fields.get(k).context(format!("missing key field {k}"))?;
        Ok(BoxedUint::from_be_slice_vartime(
            &crate::utils::hex::decode(v)?,
        ))
    };
    let n = get("n")?;
    let e = get("e")?;
    let d = get("d")?;
    let p = get("p")?;
    let q = get("q")?;
    RsaPrivateKey::from_components(n, e, d, vec![p, q]).context("reconstruct RSA key")
}

// ---------------------------------------------------------------------------
// Minimal, dependency-free base64 encoder for the ADB public key.
// ---------------------------------------------------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(input: &[u8]) -> String {
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::traits::SignatureScheme;
    use sha1::{Digest, Sha1};
    #[test]
    fn sign_token_matches_boringssl_raw_digest_semantics() {
        let key = AuthKey::generate().expect("generate key");
        let token = b"adb-auth-challenge-0";

        let sig = key.sign_token(token).expect("sign token");
        assert_eq!(sig.len(), 256);

        // BoringSSL RSA_verify(NID_sha1, token, 20, sig): SHA1 DigestInfo prefix
        // followed by the raw token, NOT SHA1(token).
        let ok = Pkcs1v15Sign::new::<Sha1>()
            .verify(&key.public, token, &sig)
            .is_ok();
        assert!(
            ok,
            "device-style RSA PKCS#1 v1.5 verification of raw token failed"
        );

        // A signature over SHA1(token) (the old buggy behavior) must not verify.
        let hashed: Vec<u8> = Sha1::digest(token).to_vec();
        let hashed_sig = key
            .private
            .sign_with_rng(&mut rand::rng(), Pkcs1v15Sign::new::<Sha1>(), &hashed)
            .unwrap();
        let wrong = Pkcs1v15Sign::new::<Sha1>()
            .verify(&key.public, token, &hashed_sig)
            .is_ok();
        assert!(
            !wrong,
            "hashed-token signature should be rejected by adbd semantics"
        );
    }

    #[test]
    fn public_key_uses_android_mincrypt_layout() {
        let key = AuthKey::generate().expect("generate key");
        let encoded = android_pubkey_encode(&key.public).expect("encode Android public key");
        assert_eq!(encoded.len(), 524);
        assert_eq!(u32::from_le_bytes(encoded[0..4].try_into().unwrap()), 64);

        let n0inv = u32::from_le_bytes(encoded[4..8].try_into().unwrap());
        let n_le = key.public.n().to_le_bytes();
        let n0 = u32::from_le_bytes(n_le[0..4].try_into().unwrap());
        assert_eq!(n0.wrapping_mul(n0inv), u32::MAX);
        assert_eq!(&encoded[8..264], n_le.as_ref());

        let exponent = u32::from_le_bytes(encoded[520..524].try_into().unwrap());
        assert_eq!(exponent, 65537);
        let b64 = key.public_key_string.split_whitespace().next().unwrap();
        assert_eq!(b64.len(), 700, "base64(524 bytes) must be 700 characters");
    }

    /// Unix: freshly written private keys must be owner-only (0600).
    #[cfg(unix)]
    #[test]
    fn private_key_file_has_owner_only_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("adb_rs_key_mode_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        create_private_dir(&dir);
        let key_path = dir.join("adbkey");
        let key = AuthKey::generate().unwrap();
        write_private_file(&key_path, serialize_key_file(&key.private)).unwrap();

        let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "private key must not be group/world readable");

        let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "key directory must be owner-only");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Loads the on-disk key produced by an older adb-rs build (legacy hex
    /// `n=/e=/d=/p=/q=` format) and confirms it reconstructs into a working key.
    /// Skipped on machines without a previously-generated local key.
    #[test]
    fn legacy_hex_key_file_loads_and_signs() {
        let path = crate::utils::adb_key_path();
        if !path.exists() {
            return;
        }
        let text = std::fs::read_to_string(&path).expect("read key file");
        let private = parse_key_file(&text).expect("parse existing key (legacy hex or PEM)");
        let public = RsaPublicKey::from(&private);
        let auth = AuthKey {
            private,
            public,
            public_key_string: String::new(),
        };
        // A broken reconstruction would fail here.
        let _ = auth
            .sign_token(b"0123456789abcdefghij")
            .expect("sign with loaded legacy key");
    }
}
