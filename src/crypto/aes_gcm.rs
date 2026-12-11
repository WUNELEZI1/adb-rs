//! AES-128-GCM, implemented in-tree.
//!
//! Pairing only ever needs AES-128-GCM with 12-byte nonces: TLS 1.3 records
//! (RFC 8446) and the `PeerInfo` messages. AES-128 follows FIPS-197, GCM follows
//! NIST SP 800-38D. Replacing the `aes-gcm` crate removes its whole subtree
//! (`aes`, `cipher`, `ghash`, `universal-hash`, `polyval`, ...).
//!
//! Side channels: the S-box is a table lookup, which is the same trade-off the
//! previous dependency made in software mode. Pairing runs over a local transport
//! and does not expose a remote timing oracle.

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

#[inline]
fn xtime(b: u8) -> u8 {
    (b << 1) ^ if b & 0x80 != 0 { 0x1b } else { 0 }
}

fn expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    let mut rcon = 1u8;
    for i in 1..11 {
        let prev = rk[i - 1];
        // RotWord + SubWord over the last column, then the round constant.
        let t0 = SBOX[prev[13] as usize] ^ rcon;
        let t1 = SBOX[prev[14] as usize];
        let t2 = SBOX[prev[15] as usize];
        let t3 = SBOX[prev[12] as usize];
        rk[i][0] = prev[0] ^ t0;
        rk[i][1] = prev[1] ^ t1;
        rk[i][2] = prev[2] ^ t2;
        rk[i][3] = prev[3] ^ t3;
        for j in 4..16 {
            rk[i][j] = prev[j] ^ rk[i][j - 4];
        }
        rcon = xtime(rcon);
    }
    rk
}

fn add_round_key(s: &mut [u8; 16], k: &[u8; 16]) {
    for i in 0..16 {
        s[i] ^= k[i];
    }
}

fn sub_bytes(s: &mut [u8; 16]) {
    for b in s.iter_mut() {
        *b = SBOX[*b as usize];
    }
}

/// The state is column-major: `s[r + 4c]`. Row `r` rotates left by `r`.
fn shift_rows(s: &mut [u8; 16]) {
    let t = s[1];
    s[1] = s[5];
    s[5] = s[9];
    s[9] = s[13];
    s[13] = t;

    let (a, b) = (s[2], s[6]);
    s[2] = s[10];
    s[6] = s[14];
    s[10] = a;
    s[14] = b;

    let t = s[15];
    s[15] = s[11];
    s[11] = s[7];
    s[7] = s[3];
    s[3] = t;
}

fn mix_columns(s: &mut [u8; 16]) {
    for c in 0..4 {
        let i = 4 * c;
        let (a0, a1, a2, a3) = (s[i], s[i + 1], s[i + 2], s[i + 3]);
        s[i] = xtime(a0) ^ (xtime(a1) ^ a1) ^ a2 ^ a3;
        s[i + 1] = a0 ^ xtime(a1) ^ (xtime(a2) ^ a2) ^ a3;
        s[i + 2] = a0 ^ a1 ^ xtime(a2) ^ (xtime(a3) ^ a3);
        s[i + 3] = (xtime(a0) ^ a0) ^ a1 ^ a2 ^ xtime(a3);
    }
}

/// Carry-less multiplication in GF(2^128) with the GCM reduction polynomial.
fn gf_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        let lsb = v & 1;
        v >>= 1;
        if lsb == 1 {
            v ^= 0xE100_0000_0000_0000_0000_0000_0000_0000u128;
        }
    }
    z
}

struct GHash {
    h: u128,
    y: u128,
}

impl GHash {
    fn new(h: u128) -> Self {
        Self { h, y: 0 }
    }

    /// Absorbs `data`, zero-padding the final partial block.
    fn update(&mut self, data: &[u8]) {
        for chunk in data.chunks(16) {
            let mut block = [0u8; 16];
            block[..chunk.len()].copy_from_slice(chunk);
            self.y = gf_mul(self.y ^ u128::from_be_bytes(block), self.h);
        }
    }

    fn finish(self) -> u128 {
        self.y
    }
}

fn inc32(counter: &mut [u8; 16]) {
    let c = u32::from_be_bytes(counter[12..16].try_into().unwrap()).wrapping_add(1);
    counter[12..16].copy_from_slice(&c.to_be_bytes());
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// AES-128-GCM with the authenticated ciphertext layout `ciphertext || tag`.
pub struct Aes128Gcm {
    round_keys: [[u8; 16]; 11],
}

impl Aes128Gcm {
    pub fn new(key: &[u8]) -> Self {
        assert_eq!(key.len(), 16, "AES-128 requires a 16-byte key");
        let mut k = [0u8; 16];
        k.copy_from_slice(key);
        Self {
            round_keys: expand_key(&k),
        }
    }

    fn encrypt_block(&self, mut block: [u8; 16]) -> [u8; 16] {
        add_round_key(&mut block, &self.round_keys[0]);
        for round in 1..10 {
            sub_bytes(&mut block);
            shift_rows(&mut block);
            mix_columns(&mut block);
            add_round_key(&mut block, &self.round_keys[round]);
        }
        sub_bytes(&mut block);
        shift_rows(&mut block);
        add_round_key(&mut block, &self.round_keys[10]);
        block
    }

    fn compute_tag(&self, h: u128, j0: &[u8; 16], aad: &[u8], ct: &[u8]) -> [u8; 16] {
        let mut g = GHash::new(h);
        g.update(aad);
        g.update(ct);
        let lengths =
            ((aad.len() as u64 * 8) as u128) << 64 | (ct.len() as u64 * 8) as u128;
        g.update(&lengths.to_be_bytes());
        let s = g.finish().to_be_bytes();
        let mask = self.encrypt_block(*j0);
        let mut tag = [0u8; 16];
        for i in 0..16 {
            tag[i] = mask[i] ^ s[i];
        }
        tag
    }

    pub fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let h = u128::from_be_bytes(self.encrypt_block([0u8; 16]));
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;

        let mut out = Vec::with_capacity(plaintext.len() + 16);
        let mut counter = j0;
        for chunk in plaintext.chunks(16) {
            inc32(&mut counter);
            let ks = self.encrypt_block(counter);
            for (i, b) in chunk.iter().enumerate() {
                out.push(b ^ ks[i]);
            }
        }

        let tag = self.compute_tag(h, &j0, aad, &out);
        out.extend_from_slice(&tag);
        out
    }

    /// Returns `None` when the tag does not verify.
    pub fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], ciphertext: &[u8]) -> Option<Vec<u8>> {
        if ciphertext.len() < 16 {
            return None;
        }
        let (ct, tag) = ciphertext.split_at(ciphertext.len() - 16);

        let h = u128::from_be_bytes(self.encrypt_block([0u8; 16]));
        let mut j0 = [0u8; 16];
        j0[..12].copy_from_slice(nonce);
        j0[15] = 1;

        let expected = self.compute_tag(h, &j0, aad, ct);
        if !ct_eq(&expected, tag) {
            return None;
        }

        let mut out = Vec::with_capacity(ct.len());
        let mut counter = j0;
        for chunk in ct.chunks(16) {
            inc32(&mut counter);
            let ks = self.encrypt_block(counter);
            for (i, b) in chunk.iter().enumerate() {
                out.push(b ^ ks[i]);
            }
        }
        Some(out)
    }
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

    /// FIPS-197 appendix C.1.
    #[test]
    fn aes128_fips197_block() {
        let cipher = Aes128Gcm::new(&hex("000102030405060708090a0b0c0d0e0f"));
        let ct = cipher.encrypt_block([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ]);
        assert_eq!(
            ct.to_vec(),
            hex("69c4e0d86a7b0430d8cdb78070b4c55a"),
            "AES-128 single block"
        );
    }

    /// GCM specification test case 1 (all-zero key and nonce, empty input).
    #[test]
    fn gcm_tc1_empty() {
        let cipher = Aes128Gcm::new(&[0u8; 16]);
        let out = cipher.encrypt(&[0u8; 12], &[], b"");
        assert_eq!(out, hex("58e2fccefa7e3061367f1d57a4e7455a"));
    }

    /// GCM specification test case 2 (one zero block).
    #[test]
    fn gcm_tc2_one_block() {
        let cipher = Aes128Gcm::new(&[0u8; 16]);
        let out = cipher.encrypt(&[0u8; 12], &[], &[0u8; 16]);
        assert_eq!(
            out,
            hex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf")
        );
    }

    /// GCM specification test case 3 (non-zero key/nonce, 64-byte input).
    #[test]
    fn gcm_tc3_64_bytes() {
        let cipher = Aes128Gcm::new(&hex("feffe9928665731c6d6a8f9467308308"));
        let nonce: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let pt = hex(
            "d9313225f88406e5a55909c5aff5269a\
             86a7a9531534f7da2e4c303d8a318a72\
             1c3c0c95956809532fcf0e2449a6b525\
             b16aedf5aa0de657ba637b391aafd255",
        );
        let out = cipher.encrypt(&nonce, &[], &pt);
        let expected = hex(
            "42831ec2217774244b7221b784d0d49c\
             e3aa212f2c02a4e035c17e2329aca12e\
             21d514b25466931c7d8f6a5aac84aa05\
             1ba30b396a0aac973d58e091473f5985\
             4d5c2af327cd64a62cf35abd2ba6fab4",
        );
        assert_eq!(out, expected);
    }

    /// GCM test case 4: 20 bytes of authenticated data.
    #[test]
    fn gcm_tc4_with_aad() {
        let cipher = Aes128Gcm::new(&hex("feffe9928665731c6d6a8f9467308308"));
        let nonce: [u8; 12] = hex("cafebabefacedbaddecaf888").try_into().unwrap();
        let aad = hex("feedfacedeadbeeffeedfacedeadbeefabaddad2");
        let pt = hex(
            "d9313225f88406e5a55909c5aff5269a\
             86a7a9531534f7da2e4c303d8a318a72\
             1c3c0c95956809532fcf0e2449a6b525\
             b16aedf5aa0de657ba637b39",
        );
        let out = cipher.encrypt(&nonce, &aad, &pt);
        let expected = hex(
            "42831ec2217774244b7221b784d0d49c\
             e3aa212f2c02a4e035c17e2329aca12e\
             21d514b25466931c7d8f6a5aac84aa05\
             1ba30b396a0aac973d58e091\
             5bc94fbc3221a5db94fae95ae7121a47",
        );
        assert_eq!(out, expected);
    }

    #[test]
    fn roundtrip_and_tamper() {
        let cipher = Aes128Gcm::new(&hex("00112233445566778899aabbccddeeff"));
        let nonce = [7u8; 12];
        let pt = b"the quick brown fox jumps over the lazy dog";
        let ct = cipher.encrypt(&nonce, b"header", pt);
        assert_eq!(
            cipher.decrypt(&nonce, b"header", &ct).unwrap(),
            pt.to_vec()
        );
        // Wrong AAD, wrong nonce, and a flipped tag bit must all fail.
        assert!(cipher.decrypt(&nonce, b"other", &ct).is_none());
        assert!(cipher.decrypt(&[8u8; 12], b"header", &ct).is_none());
        let mut bad = ct.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(cipher.decrypt(&nonce, b"header", &bad).is_none());
    }
    /// Interop hook: write a known vector for an independent implementation to verify.
    #[test]
    #[ignore]
    fn interop_export() {
        let key = [0x42u8; 16];
        let nonce = [0x24u8; 12];
        let aad = b"tls-record-header";
        let mut pt = Vec::new();
        for i in 0..1000usize {
            pt.push((i % 251) as u8);
        }
        let cipher = Aes128Gcm::new(&key);
        let ct = cipher.encrypt(&nonce, aad, &pt);
        std::fs::write("/tmp/adbrs_gcm_ct.bin", &ct).unwrap();
        std::fs::write("/tmp/adbrs_gcm_key.bin", key).unwrap();
        std::fs::write("/tmp/adbrs_gcm_nonce.bin", nonce).unwrap();
        std::fs::write("/tmp/adbrs_gcm_aad.bin", aad).unwrap();
        std::fs::write("/tmp/adbrs_gcm_pt.bin", &pt).unwrap();
    }

    /// Decrypt a ciphertext produced by an independent implementation.
    #[test]
    #[ignore]
    fn interop_import() {
        let key = std::fs::read("/tmp/adbrs_gcm_key.bin").unwrap();
        let nonce: [u8; 12] = std::fs::read("/tmp/adbrs_gcm_nonce.bin")
            .unwrap()
            .try_into()
            .unwrap();
        let aad = std::fs::read("/tmp/adbrs_gcm_aad.bin").unwrap();
        let pt = std::fs::read("/tmp/adbrs_gcm_pt.bin").unwrap();
        let ct = std::fs::read("/tmp/adbrs_gcm_py_ct.bin").unwrap();
        let cipher = Aes128Gcm::new(&key);
        assert_eq!(cipher.decrypt(&nonce, &aad, &ct).unwrap(), pt);
    }

}
