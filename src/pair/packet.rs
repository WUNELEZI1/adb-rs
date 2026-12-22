//! Pairing packet codec and message-layer encryption.
//!
//! Wire format (AOSP `pairing_connection.cpp`):
//!
//! ```text
//! struct PairingPacketHeader {   // 6 bytes, packed
//!     uint8_t  version;          // always 1
//!     uint8_t  type;             // 0 = SPAKE2_MSG, 1 = PEER_INFO
//!     uint32_t payload;          // big-endian
//! };
//! ```
//!
//! The `PEER_INFO` payload is the AES-128-GCM ciphertext (+16-byte tag) of the
//! fixed 8192-byte `PeerInfo` (type + data[8191]); the key is derived via
//! HKDF-SHA256 from the 64 bytes exported by SPAKE2.

use crate::crypto::aes_gcm::Aes128Gcm;
use crate::error::Result;

/// Total `PeerInfo` length (AOSP `kMaxPeerInfoSize`).
pub const PEER_INFO_SIZE: usize = 8192;
pub const VERSION: u8 = 1;

pub const TYPE_SPAKE2_MSG: u8 = 0;
pub const TYPE_PEER_INFO: u8 = 1;

/// `PeerInfoType`.
pub const PEER_RSA_PUB_KEY: u8 = 0;
pub const PEER_DEVICE_GUID: u8 = 1;

pub fn encode_header(typ: u8, payload_len: usize) -> [u8; 6] {
    let mut h = [0u8; 6];
    h[0] = VERSION;
    h[1] = typ;
    h[2..6].copy_from_slice(&(payload_len as u32).to_be_bytes());
    h
}

/// Parse the 6-byte header; returns (type, payload_len).
pub fn decode_header(h: &[u8; 6]) -> Result<(u8, usize)> {
    if h[0] != VERSION {
        crate::bail!("unsupported pairing packet version: {}", h[0]);
    }
    let typ = h[1];
    if typ != TYPE_SPAKE2_MSG && typ != TYPE_PEER_INFO {
        crate::bail!("unknown pairing packet type: {typ}");
    }
    let len = u32::from_be_bytes([h[2], h[3], h[4], h[5]]) as usize;
    if len == 0 || len > PEER_INFO_SIZE * 2 {
        crate::bail!("invalid pairing packet payload length: {len}");
    }
    Ok((typ, len))
}

/// Build the 8192-byte PeerInfo: type byte + data (zero padded).
pub fn build_peer_info(typ: u8, data: &[u8]) -> Result<[u8; PEER_INFO_SIZE]> {
    // Keep a NUL terminator inside `data[8191]`, matching AOSP's
    // `CHECK_LE(public_key.size(), sizeof(system_info.data) - 1)`.
    if data.len() > PEER_INFO_SIZE - 2 {
        crate::bail!("PeerInfo data too long: {} bytes", data.len());
    }
    let mut out = [0u8; PEER_INFO_SIZE];
    out[0] = typ;
    out[1..1 + data.len()].copy_from_slice(data);
    Ok(out)
}

/// Extract the type and effective data from a PeerInfo (trailing zeros stripped).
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

/// Pairing message layer: AES-128-GCM, sequence starting at 0, nonce = LE(seq) || 0.
pub struct PairingCipher {
    cipher: Aes128Gcm,
    enc_seq: u64,
    dec_seq: u64,
}

impl PairingCipher {
    /// Derive the key from the 64 bytes exported by SPAKE2.
    pub fn new(key_material: &[u8]) -> Result<Self> {
        let mut key = [0u8; 16];
        crate::crypto::hkdf(
            &[],
            key_material,
            b"adb pairing_auth aes-128-gcm key",
            &mut key,
        );
        Ok(Self {
            cipher: Aes128Gcm::new(&key),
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
        let ct = self.cipher.encrypt(&nonce, &[], plain);
        self.enc_seq += 1;
        Ok(ct)
    }

    pub fn decrypt(&mut self, cipher_text: &[u8]) -> Result<Vec<u8>> {
        let nonce = Self::nonce(self.dec_seq);
        let pt = self
            .cipher
            .decrypt(&nonce, &[], cipher_text)
            .ok_or_else(|| {
                crate::anyhow!("pairing message decryption failed (wrong pairing code?)")
            })?;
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
        // The second message must use an incremented nonce or decryption fails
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

    #[test]
    fn peer_info_leaves_a_nul_byte_like_aosp() {
        assert!(build_peer_info(PEER_RSA_PUB_KEY, &[1u8; PEER_INFO_SIZE - 2]).is_ok());
        assert!(build_peer_info(PEER_RSA_PUB_KEY, &[1u8; PEER_INFO_SIZE - 1]).is_err());
    }

    #[test]
    fn header_accepts_aosp_max_payload_and_rejects_more() {
        let ok = encode_header(TYPE_PEER_INFO, PEER_INFO_SIZE * 2);
        assert_eq!(
            decode_header(&ok).unwrap(),
            (TYPE_PEER_INFO, PEER_INFO_SIZE * 2)
        );
        let too_big = encode_header(TYPE_PEER_INFO, PEER_INFO_SIZE * 2 + 1);
        assert!(decode_header(&too_big).is_err());
    }
}
