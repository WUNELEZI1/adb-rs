//! Generate a throwaway self-signed X.509 certificate (for pairing TLS).
//!
//! AOSP pairing gives each side a self-signed certificate for mutual TLS 1.3, but the **server
//! does not verify the peer** (`SetCertVerifyCallback([](X509_STORE_CTX*) { return 1; })`).
//! So we only need a structurally valid certificate BoringSSL can parse; no CA, extensions
//! or SAN. DER encoding is hand-written (~100 lines) and signing reuses the `rsa` crate.

use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs1v15::SigningKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha2::Sha256;

use crate::error::{Context, Result};

/// One DER TLV: tag + length + content.
fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 6);
    out.push(tag);
    let n = content.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        let bytes = n.to_be_bytes();
        let first = bytes
            .iter()
            .position(|&b| b != 0)
            .unwrap_or(bytes.len() - 1);
        let len_bytes = &bytes[first..];
        out.push(0x80 | len_bytes.len() as u8);
        out.extend_from_slice(len_bytes);
    }
    out.extend_from_slice(content);
    out
}

fn seq(children: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x30, &children.concat())
}

fn set(children: &[Vec<u8>]) -> Vec<u8> {
    tlv(0x31, &children.concat())
}

/// DER INTEGER: strip leading zeros and prepend 0x00 when the top bit is set to stay positive.
fn integer(value: &[u8]) -> Vec<u8> {
    let mut v = value;
    while v.len() > 1 && v[0] == 0 {
        v = &v[1..];
    }
    let mut body = Vec::with_capacity(v.len() + 1);
    if v[0] & 0x80 != 0 {
        body.push(0);
    }
    body.extend_from_slice(v);
    tlv(0x02, &body)
}

/// DER OID (content is the encoded arc string, without tag/len).
fn oid(encoded: &[u8]) -> Vec<u8> {
    tlv(0x06, encoded)
}

fn null() -> Vec<u8> {
    vec![0x05, 0x00]
}

/// `sha256WithRSAEncryption` 1.2.840.113549.1.1.11
fn oid_sha256_with_rsa() -> Vec<u8> {
    oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b])
}

/// `rsaEncryption` 1.2.840.113549.1.1.1
fn oid_rsa_encryption() -> Vec<u8> {
    oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01])
}

/// `commonName` 2.5.4.3
fn oid_common_name() -> Vec<u8> {
    oid(&[0x55, 0x04, 0x03])
}

fn algorithm_sha256_rsa() -> Vec<u8> {
    seq(&[oid_sha256_with_rsa(), null()])
}

fn name(cn: &str) -> Vec<u8> {
    // SET { SEQUENCE { OID cn, UTF8String value } }
    seq(&[set(&[seq(&[oid_common_name(), tlv(0x0c, cn.as_bytes())])])])
}

/// UTCTime: `YYMMDDHHMMSSZ`. The pairing certificate only needs to cover the handshake moment.
fn utc_time(yy: u8, mm: u8, dd: u8) -> Vec<u8> {
    let s = format!("{yy:02}{mm:02}{dd:02}000000Z");
    tlv(0x17, s.as_bytes())
}

/// Generate a (certificate DER, private key) pair. `cn` is for debugging only; the server does not verify it.
pub fn self_signed(cn: &str) -> Result<(Vec<u8>, RsaPrivateKey)> {
    let mut rng = rand::rng();
    let private =
        RsaPrivateKey::new(&mut rng, 2048).context("failed to generate the pairing RSA key")?;
    let cert = self_signed_with_key(cn, &private)?;
    Ok((cert, private))
}

/// Build a self-signed certificate for an **existing** RSA key (used for STLS wireless
/// connections: adbd matches the certificate's public key against its trusted adb_keys).
pub fn self_signed_with_key(cn: &str, private: &RsaPrivateKey) -> Result<Vec<u8>> {
    let mut rng = rand::rng();
    let public = RsaPublicKey::from(private);

    // serial: 16 random bytes as a positive integer
    let mut serial = [0u8; 16];
    rand::RngExt::fill(&mut rng, &mut serial);
    serial[0] &= 0x7f;

    let pub_der = public
        .to_pkcs1_der()
        .context("failed to encode the RSA public key")?;
    let spki = seq(&[
        seq(&[oid_rsa_encryption(), null()]),
        tlv(0x03, &{
            let mut b = vec![0u8]; // BIT STRING unused-bits count
            b.extend_from_slice(pub_der.as_bytes());
            b
        }),
    ]);

    let validity = seq(&[utc_time(25, 1, 1), utc_time(35, 1, 1)]);

    // version [0] EXPLICIT INTEGER 2
    let version = tlv(0xa0, &integer(&[2]));

    let tbs = seq(&[
        version,
        integer(&serial),
        algorithm_sha256_rsa(),
        name(cn),
        validity,
        name(cn),
        spki,
    ]);

    // SHA256 + PKCS#1 v1.5 signature
    let signing_key = SigningKey::<Sha256>::from(private.clone());
    let signature = signing_key
        .try_sign_with_rng(&mut rng, &tbs)
        .context("failed to sign the self-signed certificate")?;

    let cert = seq(&[
        tbs,
        algorithm_sha256_rsa(),
        tlv(0x03, &{
            let mut b = vec![0u8];
            b.extend_from_slice(&signature.to_vec());
            b
        }),
    ]);

    Ok(cert)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn der_length_encoding() {
        assert_eq!(tlv(0x04, &[1, 2, 3]), vec![0x04, 0x03, 1, 2, 3]);
        // 128-byte content requires the long-form length
        let long = tlv(0x04, &[0u8; 128]);
        assert_eq!(&long[..3], &[0x04, 0x81, 0x80]);
        let longer = tlv(0x04, &[0u8; 300]);
        assert_eq!(&longer[..4], &[0x04, 0x82, 0x01, 0x2c]);
    }

    #[test]
    fn integer_strips_and_pads() {
        assert_eq!(integer(&[0, 0, 1]), vec![0x02, 0x01, 0x01]);
        assert_eq!(integer(&[0x80]), vec![0x02, 0x02, 0x00, 0x80]);
    }

    #[test]
    fn certificate_parses_as_der() {
        let (der, _key) = self_signed("adb-rs-test").unwrap();
        // top level must be a SEQUENCE
        assert_eq!(der[0], 0x30);
        assert!(
            der.len() > 500,
            "unexpected certificate length: {}",
            der.len()
        );
        // the CN UTF8String must appear inside
        let needle = b"adb-rs-test";
        assert!(
            der.windows(needle.len()).any(|w| w == needle),
            "CN not found in certificate"
        );
    }
}

#[cfg(test)]
mod dump {
    /// For manual inspection: `cargo test write_der -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn write_der_for_openssl() {
        let (der, _) = super::self_signed("adb-rs-test").unwrap();
        std::fs::write("/tmp/adb-rs-cert.der", &der).unwrap();
        println!("wrote {} bytes", der.len());
    }
}
