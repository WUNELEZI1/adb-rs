//! 生成一次性自签 X.509 证书（配对 TLS 用）。
//!
//! AOSP 的配对让双方各拿一张自签证书做 TLS 1.3 双向认证，但**服务端不校验
//! 对端证书**（`SetCertVerifyCallback([](X509_STORE_CTX*) { return 1; })`）。
//! 所以这里只需要一张结构合法、能被 BoringSSL 解析的证书，不需要 CA、扩展
//! 或 SAN。DER 编码手写（约 100 行），签名复用 `rsa` crate。

use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs1v15::SigningKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use rsa::{RsaPrivateKey, RsaPublicKey};
use sha2::Sha256;

use crate::error::{Context, Result};

/// 一个 DER TLV：tag + 长度 + 内容。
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

/// DER INTEGER：去掉前导零，若最高位为 1 则补 0x00 保持正数。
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

/// DER OID（内容为已编码的弧串，不含 tag/len）。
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

/// UTCTime：`YYMMDDHHMMSSZ`。配对证书有效期只需覆盖握手瞬间。
fn utc_time(yy: u8, mm: u8, dd: u8) -> Vec<u8> {
    let s = format!("{yy:02}{mm:02}{dd:02}000000Z");
    tlv(0x17, s.as_bytes())
}

/// 生成 (证书 DER, 私钥) 对。`cn` 只用于调试显示，服务端不校验。
pub fn self_signed(cn: &str) -> Result<(Vec<u8>, RsaPrivateKey)> {
    let mut rng = rand::rng();
    let private = RsaPrivateKey::new(&mut rng, 2048).context("生成配对用 RSA 密钥失败")?;
    let public = RsaPublicKey::from(&private);

    // serial：16 字节随机正整数
    let mut serial = [0u8; 16];
    rand::RngExt::fill(&mut rng, &mut serial);
    serial[0] &= 0x7f;

    let pub_der = public.to_pkcs1_der().context("编码 RSA 公钥失败")?;
    let spki = seq(&[
        seq(&[oid_rsa_encryption(), null()]),
        tlv(0x03, &{
            let mut b = vec![0u8]; // BIT STRING 的 unused-bits 计数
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

    // SHA256 + PKCS#1 v1.5 签名
    let signing_key = SigningKey::<Sha256>::from(private.clone());
    let signature = signing_key
        .try_sign_with_rng(&mut rng, &tbs)
        .context("自签证书签名失败")?;

    let cert = seq(&[
        tbs,
        algorithm_sha256_rsa(),
        tlv(0x03, &{
            let mut b = vec![0u8];
            b.extend_from_slice(&signature.to_vec());
            b
        }),
    ]);

    Ok((cert, private))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn der_length_encoding() {
        assert_eq!(tlv(0x04, &[1, 2, 3]), vec![0x04, 0x03, 1, 2, 3]);
        // 128 字节内容必须用长形式长度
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
        // 顶层必须是 SEQUENCE
        assert_eq!(der[0], 0x30);
        assert!(der.len() > 500, "证书长度异常: {}", der.len());
        // 内部应当出现 CN 的 UTF8String
        let needle = b"adb-rs-test";
        assert!(
            der.windows(needle.len()).any(|w| w == needle),
            "证书里找不到 CN"
        );
    }
}

#[cfg(test)]
mod dump {
    /// 手工验证用：`cargo test write_der -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn write_der_for_openssl() {
        let (der, _) = super::self_signed("adb-rs-test").unwrap();
        std::fs::write("/tmp/adb-rs-cert.der", &der).unwrap();
        println!("wrote {} bytes", der.len());
    }
}
