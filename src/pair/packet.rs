//! 配对包编解码与消息层加密。
//!
//! 线上格式（AOSP `pairing_connection.cpp`）：
//!
//! ```text
//! struct PairingPacketHeader {   // 6 字节，packed
//!     uint8_t  version;          // 固定 1
//!     uint8_t  type;             // 0 = SPAKE2_MSG, 1 = PEER_INFO
//!     uint32_t payload;          // 大端
//! };
//! ```
//!
//! `PEER_INFO` 的负载是 8192 字节定长 `PeerInfo`（type + data[8191]）的
//! AES-128-GCM 密文（+16 字节 tag），密钥由 SPAKE2 导出的 64 字节材料经
//! HKDF-SHA256 派生。

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use hkdf::Hkdf;
use sha2::Sha256;

use crate::error::Result;

/// `PeerInfo` 的总长度（AOSP `kMaxPeerInfoSize`）。
pub const PEER_INFO_SIZE: usize = 8192;
pub const VERSION: u8 = 1;

pub const TYPE_SPAKE2_MSG: u8 = 0;
pub const TYPE_PEER_INFO: u8 = 1;

/// `PeerInfoType`。
pub const PEER_RSA_PUB_KEY: u8 = 0;
pub const PEER_DEVICE_GUID: u8 = 1;

pub fn encode_header(typ: u8, payload_len: usize) -> [u8; 6] {
    let mut h = [0u8; 6];
    h[0] = VERSION;
    h[1] = typ;
    h[2..6].copy_from_slice(&(payload_len as u32).to_be_bytes());
    h
}

/// 解析 6 字节头；返回 (type, payload_len)。
pub fn decode_header(h: &[u8; 6]) -> Result<(u8, usize)> {
    if h[0] != VERSION {
        crate::bail!("配对包版本不支持: {}", h[0]);
    }
    let typ = h[1];
    if typ != TYPE_SPAKE2_MSG && typ != TYPE_PEER_INFO {
        crate::bail!("配对包类型未知: {typ}");
    }
    let len = u32::from_be_bytes([h[2], h[3], h[4], h[5]]) as usize;
    if len == 0 || len > PEER_INFO_SIZE * 2 {
        crate::bail!("配对包负载长度异常: {len}");
    }
    Ok((typ, len))
}

/// 构造 8192 字节的 PeerInfo：type 字节 + 数据（其余补零）。
pub fn build_peer_info(typ: u8, data: &[u8]) -> Result<[u8; PEER_INFO_SIZE]> {
    if data.len() > PEER_INFO_SIZE - 1 {
        crate::bail!("PeerInfo 数据过长: {} 字节", data.len());
    }
    let mut out = [0u8; PEER_INFO_SIZE];
    out[0] = typ;
    out[1..1 + data.len()].copy_from_slice(data);
    Ok(out)
}

/// 从 PeerInfo 里取出 type 与有效数据（去掉尾部补零）。
pub fn parse_peer_info(buf: &[u8]) -> (u8, Vec<u8>) {
    if buf.is_empty() {
        return (0, Vec::new());
    }
    let typ = buf[0];
    let data = &buf[1..];
    let end = data
        .iter()
        .rposition(|&b| b != 0)
        .map(|i| i + 1)
        .unwrap_or(0);
    (typ, data[..end].to_vec())
}

/// 配对消息层：AES-128-GCM，序号从 0 起，nonce = LE(seq) || 0。
pub struct PairingCipher {
    cipher: Aes128Gcm,
    enc_seq: u64,
    dec_seq: u64,
}

impl PairingCipher {
    /// 由 SPAKE2 导出的 64 字节材料派生密钥。
    pub fn new(key_material: &[u8]) -> Result<Self> {
        let hk = Hkdf::<Sha256>::new(None, key_material);
        let mut key = [0u8; 16];
        hk.expand(b"adb pairing_auth aes-128-gcm key", &mut key)
            .map_err(|_| crate::anyhow!("配对密钥派生失败"))?;
        Ok(Self {
            cipher: Aes128Gcm::new_from_slice(&key).expect("16 字节密钥"),
            enc_seq: 0,
            dec_seq: 0,
        })
    }

    fn nonce(seq: u64) -> [u8; 12] {
        let mut n = [0u8; 12];
        n[..8].copy_from_slice(&seq.to_le_bytes());
        n
    }

    pub fn encrypt(&mut self, plain: &[u8]) -> Result<Vec<u8>> {
        let nonce = Self::nonce(self.enc_seq);
        let ct = self
            .cipher
            .encrypt(&Nonce::from(nonce), plain)
            .map_err(|_| crate::anyhow!("配对消息加密失败"))?;
        self.enc_seq += 1;
        Ok(ct)
    }

    pub fn decrypt(&mut self, cipher_text: &[u8]) -> Result<Vec<u8>> {
        let nonce = Self::nonce(self.dec_seq);
        let pt = self
            .cipher
            .decrypt(&Nonce::from(nonce), cipher_text)
            .map_err(|_| crate::anyhow!("配对消息解密失败（配对码不匹配？）"))?;
        self.dec_seq += 1;
        Ok(pt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = encode_header(TYPE_PEER_INFO, 8208);
        assert_eq!(&h[..2], &[VERSION, TYPE_PEER_INFO]);
        let (t, n) = decode_header(&h).unwrap();
        assert_eq!(t, TYPE_PEER_INFO);
        assert_eq!(n, 8208);
    }

    #[test]
    fn header_rejects_bad_version_and_size() {
        let mut h = encode_header(TYPE_SPAKE2_MSG, 32);
        h[0] = 2;
        assert!(decode_header(&h).is_err());
        let h = encode_header(TYPE_SPAKE2_MSG, 0);
        assert!(decode_header(&h).is_err());
    }

    #[test]
    fn peer_info_roundtrip() {
        let pk = b"QAAAAB... user@host";
        let info = build_peer_info(PEER_RSA_PUB_KEY, pk).unwrap();
        assert_eq!(info.len(), PEER_INFO_SIZE);
        let (typ, data) = parse_peer_info(&info);
        assert_eq!(typ, PEER_RSA_PUB_KEY);
        assert_eq!(data, pk);
    }

    #[test]
    fn peer_info_rejects_oversize() {
        assert!(build_peer_info(PEER_RSA_PUB_KEY, &vec![7u8; PEER_INFO_SIZE]).is_err());
    }

    #[test]
    fn cipher_roundtrip_and_sequence() {
        let km = [9u8; 64];
        let mut a = PairingCipher::new(&km).unwrap();
        let mut b = PairingCipher::new(&km).unwrap();
        let msg = vec![1u8; 8192];
        let ct1 = a.encrypt(&msg).unwrap();
        assert_eq!(ct1.len(), 8208);
        let pt1 = b.decrypt(&ct1).unwrap();
        assert_eq!(pt1, msg);
        // 第二条消息的 nonce 必须递增，否则会解密失败
        let ct2 = a.encrypt(b"second").unwrap();
        assert!(b.decrypt(&ct2).is_ok());
    }

    #[test]
    fn wrong_key_fails() {
        let mut a = PairingCipher::new(&[1u8; 64]).unwrap();
        let mut b = PairingCipher::new(&[2u8; 64]).unwrap();
        let ct = a.encrypt(b"hello").unwrap();
        assert!(b.decrypt(&ct).is_err());
    }
}
