//! RSA key generation, persistence and ADB public-key formatting.
//!
//! The RSA key is persisted as PKCS#8 PEM (we reuse rsa's own pkcs1/pkcs8
//! encoders rather than hand-rolling a component format). The public key is
//! exported in the ADB wire format: `base64(PKCS#1 RSAPublicKey DER) <user>@<host>`.
//!
//! A legacy hex-component format (`n=/e=/d=/p=/q=`) from earlier adb-rs builds
//! is still accepted on load so an existing on-disk key keeps working.

use anyhow::{Context, Result};
use rsa::pkcs1::{DecodeRsaPrivateKey, EncodeRsaPublicKey};
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey};
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;

use crate::utils;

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
        Ok(Self { private, public, public_key_string })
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
            let private = parse_key_file(&text).context("parse adb key (PKCS#8/PKCS#1 PEM or legacy hex)")?;
            let public = RsaPublicKey::from(&private);
            let public_key_string = build_public_key_string(&public)?;
            Ok(Self { private, public, public_key_string })
        } else {
            let key = Self::generate()?;
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let text = serialize_key_file(&key.private);
            std::fs::write(path, text).context("write adb key")?;
            Ok(key)
        }
    }

    /// Sign an ADB auth token with SHA1 + PKCS#1 v1.5.
    ///
    /// ADB does **not** sign the token alone: the signed message is the token
    /// concatenated with *both* CNXN banners (`token || host_banner ||
    /// device_banner`), SHA1-hashed, then PKCS#1 v1.5 encrypted. Signing the
    /// bare token makes the device reject the signature and tear the link
    /// down.
    pub fn sign_token(
        &self,
        token: &[u8],
        host_banner: &[u8],
        device_banner: &[u8],
    ) -> Result<Vec<u8>> {
        let mut msg = Vec::with_capacity(token.len() + host_banner.len() + device_banner.len());
        msg.extend_from_slice(token);
        msg.extend_from_slice(host_banner);
        msg.extend_from_slice(device_banner);
        let signing_key = SigningKey::<Sha1>::from(self.private.clone());
        let sig = signing_key
            .try_sign_with_rng(&mut rand::rng(), &msg)
            .context("ADB token signature failed")?;
        Ok(sig.to_vec())
    }
}

fn build_public_key_string(public: &RsaPublicKey) -> Result<String> {
    let der = public.to_pkcs1_der().context("encode public key DER")?;
    let b64 = base64_encode(der.as_ref());
    Ok(format!("{} {}", b64, utils::host_tag()))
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
    Some(AuthKey { private, public, public_key_string })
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
        Ok(BoxedUint::from_be_slice_vartime(&hex::decode(v)?))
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
    use rsa::pkcs1v15::{Signature, VerifyingKey};
    use rsa::signature::Verifier;
    use sha1::Sha1;

    /// The device verifies a SHA1 + PKCS#1 v1.5 signature over
    /// `token || host_banner || device_banner`. This exercises the real ADB
    /// signing path (rand 0.10 keygen, rsa 0.10 SigningKey, PKCS#1 DER export)
    /// end-to-end without needing a live device.
    #[test]
    fn sign_token_roundtrip_verifies() {
        let key = AuthKey::generate().expect("generate key");
        let token = b"adb-auth-challenge-0123456789abcdef";
        let host = b"host::\0";
        let device = b"device::\0";

        let sig = key.sign_token(token, host, device).expect("sign token");

        let mut msg = Vec::new();
        msg.extend_from_slice(token);
        msg.extend_from_slice(host);
        msg.extend_from_slice(device);

        let verifying_key = VerifyingKey::<Sha1>::new(key.public.clone());
        let signature = Signature::try_from(sig.as_slice()).expect("parse signature");
        assert!(
            verifying_key.verify(&msg, &signature).is_ok(),
            "device-style SHA1+PKCS1v15 verification of sign_token output must pass"
        );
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
            .sign_token(b"challenge", b"host::\0", b"device::\0")
            .expect("sign with loaded legacy key");
    }
}
