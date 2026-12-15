//! SPAKE2 over edwards25519, matching BoringSSL `crypto/curve25519/spake25519.c`.
//!
//! AOSP wireless-debugging pairing uses BoringSSL's SPAKE2 variant (not RFC 9382
//! SPAKE2+): the client is alice, the device is bob, the password is the 6-digit code (or the
//! random string from a QR code), and the names are fixed to `"adb pair client"` / `"adb pair server"` (NUL included).
//!
//! This implementation is **byte-identical** to the C version, including two parts not invented here:
//! * the "small-order fixup" of `password_scalar` (clears the low 3 bits; see the BoringSSL comments);
//! * 256-bit non-modular scalar multiplication (`ge_scalarmult` accepts any 256-bit value).
//!
//! Point arithmetic and scalar reduction come from `curve25519-dalek` (a mature library; we do not roll our own curve).

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use rand::RngExt;
use sha2::{Digest, Sha512};

/// ed25519 compressed form of the first `kSpakeMSmallPrecomp` point (x||y).
const M_COMPRESSED: [u8; 32] = [
    0x5a, 0xda, 0x7e, 0x4b, 0xf6, 0xdd, 0xd9, 0xad, 0xb6, 0x62, 0x6d, 0x32, 0x13, 0x1c, 0x6b, 0x5c,
    0x51, 0xa1, 0xe3, 0x47, 0xa3, 0x47, 0x8f, 0x53, 0xcf, 0xcf, 0x44, 0x1b, 0x88, 0xee, 0xd1, 0x2e,
];

/// ed25519 compressed form of the first `kSpakeNSmallPrecomp` point (x||y).
const N_COMPRESSED: [u8; 32] = [
    0x10, 0xe3, 0xdf, 0x0a, 0xe3, 0x7d, 0x8e, 0x7a, 0x99, 0xb5, 0xfe, 0x74, 0xb4, 0x46, 0x72, 0x10,
    0x3d, 0xbd, 0xdc, 0xbd, 0x06, 0xaf, 0x68, 0x0d, 0x71, 0x32, 0x9a, 0x11, 0x69, 0x3b, 0xc7, 0x78,
];

/// Order `l` of the edwards25519 prime-order subgroup (little-endian, i.e. `kOrder`).
const ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// Matches C's `sizeof(kClientName)`: includes the trailing NUL.
const CLIENT_NAME: &[u8] = b"adb pair client\0";
const SERVER_NAME: &[u8] = b"adb pair server\0";

/// Roles in pairing: the host is alice, the device is bob.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Client,
    Server,
}

fn m_point() -> EdwardsPoint {
    CompressedEdwardsY(M_COMPRESSED)
        .decompress()
        .expect("SPAKE2 M is a valid edwards25519 point")
}

fn n_point() -> EdwardsPoint {
    CompressedEdwardsY(N_COMPRESSED)
        .decompress()
        .expect("SPAKE2 N is a valid edwards25519 point")
}

/// 256-bit little-endian addition (dropping overflow), matching C's `scalar_add`.
fn add256(a: &[u8; 32], b: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = 0u16;
    for i in 0..32 {
        let v = a[i] as u16 + b[i] as u16 + carry;
        out[i] = v as u8;
        carry = v >> 8;
    }
    out
}

/// 256-bit little-endian shift left by 1, matching C's `scalar_double`.
fn shl1(a: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = 0u8;
    for i in 0..32 {
        out[i] = (a[i] << 1) | carry;
        carry = a[i] >> 7;
    }
    out
}

/// 256-bit little-endian shift left by 3, matching C's `left_shift_3` (top 3 bits dropped).
fn left_shift_3(a: &mut [u8; 32]) {
    let mut carry = 0u8;
    for byte in a.iter_mut() {
        let next = *byte >> 5;
        *byte = (*byte << 3) | carry;
        carry = next;
    }
}

/// Non-modular scalar multiplication: matches `ge_scalarmult`, processing 256 bits bit by bit.
/// Unlike `Scalar` multiplication, the scalar is not reduced mod `l` first -- SPAKE2's mask points
/// carry small-order components, and reduction would change the result.
fn scalarmult(p: &EdwardsPoint, s: &[u8; 32]) -> EdwardsPoint {
    let mut q = EdwardsPoint::identity();
    for i in (0..256).rev() {
        q = q + q;
        if (s[i >> 3] >> (i & 7)) & 1 == 1 {
            q += p;
        }
    }
    q
}

/// State machine for one SPAKE2 exchange (corresponds to `SPAKE2_CTX`).
pub struct Spake2 {
    role: Role,
    my_name: &'static [u8],
    their_name: &'static [u8],
    private_key: [u8; 32],
    password_scalar: [u8; 32],
    password_hash: [u8; 64],
    my_msg: [u8; 32],
}

impl Spake2 {
    /// Create a context and generate our message (corresponds to `SPAKE2_generate_msg`).
    pub fn new(role: Role, password: &[u8]) -> Self {
        let (my_name, their_name) = match role {
            Role::Client => (CLIENT_NAME, SERVER_NAME),
            Role::Server => (SERVER_NAME, CLIENT_NAME),
        };

        // private_key = (random mod l) * 8
        let mut wide = [0u8; 64];
        rand::rng().fill(&mut wide);
        let mut private_key = Scalar::from_bytes_mod_order_wide(&wide).to_bytes();
        left_shift_3(&mut private_key);

        // password_hash = SHA-512(password)
        let password_hash: [u8; 64] = Sha512::digest(password).into();

        // password_scalar = hash mod l, then the small-order fixup (clear the low 3 bits).
        // The C version does this by adding 1/2/4 multiples of l; we replicate the exact process
        // because mask points carry small-order components and must keep the raw 256-bit value.
        let mut password_scalar = Scalar::from_bytes_mod_order_wide(&password_hash).to_bytes();
        let mut order = ORDER;
        for bit in 0..3 {
            if password_scalar[0] & (1 << bit) != 0 {
                password_scalar = add256(&password_scalar, &order);
            }
            order = shl1(&order);
        }

        // P = private_key * B, mask = password_scalar * (M|N), P* = P + mask
        let p = EdwardsPoint::mul_base(&Scalar::from_bytes_mod_order(private_key));
        let mask = scalarmult(
            &if role == Role::Client {
                m_point()
            } else {
                n_point()
            },
            &password_scalar,
        );
        let my_msg = (p + mask).compress().to_bytes();

        Self {
            role,
            my_name,
            their_name,
            private_key,
            password_scalar,
            password_hash,
            my_msg,
        }
    }

    /// Construct with a fixed private key (tests only, for byte-level comparison with an independent implementation).
    #[cfg(test)]
    pub fn with_private_key(role: Role, password: &[u8], private_key: [u8; 32]) -> Self {
        let (my_name, their_name) = match role {
            Role::Client => (CLIENT_NAME, SERVER_NAME),
            Role::Server => (SERVER_NAME, CLIENT_NAME),
        };
        let password_hash: [u8; 64] = Sha512::digest(password).into();
        let mut password_scalar = Scalar::from_bytes_mod_order_wide(&password_hash).to_bytes();
        let mut order = ORDER;
        for bit in 0..3 {
            if password_scalar[0] & (1 << bit) != 0 {
                password_scalar = add256(&password_scalar, &order);
            }
            order = shl1(&order);
        }
        let p = EdwardsPoint::mul_base(&Scalar::from_bytes_mod_order(private_key));
        let mask = scalarmult(
            &if role == Role::Client {
                m_point()
            } else {
                n_point()
            },
            &password_scalar,
        );
        let my_msg = (p + mask).compress().to_bytes();
        Self {
            role,
            my_name,
            their_name,
            private_key,
            password_scalar,
            password_hash,
            my_msg,
        }
    }

    /// Our public message (32 bytes).
    pub fn msg(&self) -> &[u8; 32] {
        &self.my_msg
    }

    /// Process the peer message and export 64 bytes of key material (corresponds to `SPAKE2_process_msg`).
    pub fn finish(self, their_msg: &[u8; 32]) -> Option<[u8; 64]> {
        let q_star = CompressedEdwardsY(*their_msg).decompress()?;

        // Remove the peer's mask with the same password_scalar: the peer uses the opposite point.
        let peer_mask = scalarmult(
            &if self.role == Role::Client {
                n_point()
            } else {
                m_point()
            },
            &self.password_scalar,
        );
        let q = q_star - peer_mask;
        let shared = scalarmult(&q, &self.private_key).compress().to_bytes();
        if std::env::var_os("ADB_RS_SPAKE_DEBUG").is_some() {
            let h = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            eprintln!("[spake] q_star  ={}", h(&q_star.compress().to_bytes()));
            eprintln!("[spake] peer_mask={}", h(&peer_mask.compress().to_bytes()));
            eprintln!("[spake] q_ext   ={}", h(&q.compress().to_bytes()));
            eprintln!("[spake] shared  ={}", h(&shared));
        }

        // SHA-512(LP(my_name) LP(their_name) LP(my_msg) LP(their_msg)
        //         LP(shared) LP(password_hash))
        // Name order is fixed with the client first (swapped on the bob side).
        let (first_name, second_name) = match self.role {
            Role::Client => (self.my_name, self.their_name),
            Role::Server => (self.their_name, self.my_name),
        };
        let (first_msg, second_msg) = match self.role {
            Role::Client => (&self.my_msg, their_msg),
            Role::Server => (their_msg, &self.my_msg),
        };

        let mut hasher = Sha512::new();
        for part in [
            first_name,
            second_name,
            first_msg.as_slice(),
            second_msg.as_slice(),
            shared.as_slice(),
            self.password_hash.as_slice(),
        ] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
        Some(hasher.finalize().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m_and_n_are_valid_points() {
        // A mistyped constant makes decompression fail -- this is the easiest step to get wrong.
        let _ = m_point();
        let _ = n_point();
    }

    #[test]
    fn both_sides_derive_same_key() {
        let password = b"123456";
        let alice = Spake2::new(Role::Client, password);
        let bob = Spake2::new(Role::Server, password);
        let (a_msg, b_msg) = (*alice.msg(), *bob.msg());

        let a_key = alice.finish(&b_msg).expect("alice key");
        let b_key = bob.finish(&a_msg).expect("bob key");
        assert_eq!(a_key, b_key, "the same password must derive the same key");
    }

    #[test]
    fn different_password_yields_different_key() {
        let alice = Spake2::new(Role::Client, b"111111");
        let bob = Spake2::new(Role::Server, b"222222");
        let (a_msg, b_msg) = (*alice.msg(), *bob.msg());
        let a_key = alice.finish(&b_msg).unwrap();
        let b_key = bob.finish(&a_msg).unwrap();
        assert_ne!(
            a_key, b_key,
            "different passwords must not derive the same key"
        );
    }

    #[test]
    fn message_is_deterministic_shape() {
        // Each generated message differs (random private key) but is always 32 bytes.
        let a = Spake2::new(Role::Client, b"x");
        let b = Spake2::new(Role::Client, b"x");
        assert_eq!(a.msg().len(), 32);
        assert_ne!(
            a.msg(),
            b.msg(),
            "random private keys must produce different messages"
        );
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn matches_independent_python_reference() {
        // Generated by /tmp/spake_ref.py (an independent implementation of the textbook ed25519 formulas).
        // A failure here means point arithmetic / M and N / password-scalar handling diverges from the reference.
        let pwd = b"testpass123";
        let mut pk_a = [0u8; 32];
        pk_a[..8].copy_from_slice(&1234567u64.to_le_bytes());
        let mut pk_b = [0u8; 32];
        pk_b[..8].copy_from_slice(&7654321u64.to_le_bytes());

        let a = Spake2::with_private_key(Role::Client, pwd, pk_a);
        let b = Spake2::with_private_key(Role::Server, pwd, pk_b);
        assert_eq!(
            hex(a.msg()),
            "b7ca9aae1d4a7017343a46ff95b6493ad73f99ccba4ca959aa670adfb11b3eff"
        );
        assert_eq!(
            hex(b.msg()),
            "fb11a873a1b69f68e13b93a38335c21db4b117ae04814ee33b41c955e951efd8"
        );
        let b_msg = *b.msg();
        let key = a.finish(&b_msg).unwrap();
        assert_eq!(
            hex(&key),
            "919b95465c5cf689935d25fd79d37faba7ce4934110c3abb5888419d7818cddd575b050d8891c764922ef693ce84f49b11cc5ccef74a3349cef0e13598fc132d"
        );
    }

    #[test]
    fn password_scalar_low_bits_are_cleared() {
        // Replicates the C assertion: after the fixup the low 3 bits must be 0.
        for pwd in [b"123456".as_slice(), b"000000", b"a", b"", b"testpass123"] {
            let s = Spake2::new(Role::Client, pwd);
            assert_eq!(s.password_scalar[0] & 7, 0, "pwd={pwd:?}");
        }
    }
}

#[cfg(test)]
mod x25519_check {
    use curve25519_dalek::montgomery::MontgomeryPoint;

    fn h(s: &str) -> [u8; 32] {
        (0..32)
            .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
            .collect::<Vec<u8>>()
            .try_into()
            .unwrap()
    }

    #[test]
    fn rfc7748_vector() {
        // RFC 7748 §5.2
        let alice_priv = h("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let alice_pub = h("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        let bob_priv = h("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb");
        let bob_pub = h("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
        let shared = h("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");

        let ap = MontgomeryPoint::mul_base_clamped(alice_priv).to_bytes();
        assert_eq!(ap, alice_pub, "mul_base_clamped disagrees with RFC 7748");

        let bp = MontgomeryPoint::mul_base_clamped(bob_priv).to_bytes();
        assert_eq!(bp, bob_pub, "bob public key mismatch");

        let s1 = MontgomeryPoint(bob_pub).mul_clamped(alice_priv).to_bytes();
        assert_eq!(
            s1, shared,
            "shared secret mismatch (wrong mul_clamped semantics)"
        );
    }
}
