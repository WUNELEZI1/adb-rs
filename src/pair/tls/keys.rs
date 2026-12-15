//! TLS 1.3 key schedule helpers: HKDF-Expand-Label, traffic key/IV/nonce
//! derivation and the RFC 5705 exporter.

use sha2::{Digest, Sha256};

pub(super) fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    crate::crypto::hkdf_extract(salt, ikm)
}

/// `HKDF-Expand-Label(secret, label, context, len)`.
pub(super) fn expand_label(secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
    let mut info = Vec::with_capacity(label.len() + context.len() + 12);
    let full = format!("tls13 {label}");
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push(full.len() as u8);
    info.extend_from_slice(full.as_bytes());
    info.push(context.len() as u8);
    info.extend_from_slice(context);

    let mut out = vec![0u8; len];
    crate::crypto::hkdf_expand(secret, &info, &mut out);
    out
}

/// `Derive-Secret`: `transcript_hash` must **already** be a Transcript-Hash result;
/// hashing it again here would double-hash.
pub(super) fn derive_secret(secret: &[u8], label: &str, transcript_hash: &[u8]) -> [u8; 32] {
    expand_label(secret, label, transcript_hash, 32)
        .try_into()
        .unwrap()
}

pub(super) fn key_of(secret: &[u8]) -> [u8; 16] {
    expand_label(secret, "key", &[], 16).try_into().unwrap()
}

pub(super) fn iv_of(secret: &[u8]) -> [u8; 12] {
    expand_label(secret, "iv", &[], 12).try_into().unwrap()
}

/// TLS 1.3 nonce = iv XOR the 64-bit sequence number, left-padded.
pub(super) fn make_nonce(iv: &[u8; 12], seq: u64) -> [u8; 12] {
    let mut n = *iv;
    let s = seq.to_be_bytes();
    for i in 0..8 {
        n[4 + i] ^= s[i];
    }
    n
}

pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// TLS 1.3 exporter (BoringSSL `tls13_export_keying_material`, two-layer structure).
/// Extracted as a pure function for fixed-vector regression tests.
pub(super) fn derive_exporter(exporter_master: &[u8; 32], len: usize) -> Vec<u8> {
    let empty_hash = Sha256::digest([]);
    // The first-layer label is "adb-label\0" (10 bytes, including the trailing NUL); see export_keying_material.
    let derived = expand_label(exporter_master, "adb-label\0", &empty_hash, 32);
    expand_label(&derived, "exporter", &empty_hash, len)
}

pub(super) fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    crate::crypto::hmac_sha256(key, data).to_vec()
}
