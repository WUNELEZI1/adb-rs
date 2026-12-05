//! SPAKE2 over edwards25519，对齐 BoringSSL `crypto/curve25519/spake25519.c`。
//!
//! AOSP 的无线调试配对用 BoringSSL 的 SPAKE2 变体（不是 RFC 9382 的
//! SPAKE2+）：客户端是 alice、设备是 bob，密码是 6 位配对码（或 QR 码里的
//! 随机串），双方名字固定为 `"adb pair client"` / `"adb pair server"`（含 NUL）。
//!
//! 这里的实现与 C 版本**逐字节一致**，包括两个不自研的部分：
//! * `password_scalar` 的「小阶修补」（把低 3 位清零，见 BoringSSL 注释）；
//! * 256 位非模标量乘点（`ge_scalarmult` 接受任意 256 位值）。
//!
//! 点运算与标量归约来自 `curve25519-dalek`（成熟库，不自研椭圆曲线）。

use curve25519_dalek::edwards::{CompressedEdwardsY, EdwardsPoint};
use curve25519_dalek::scalar::Scalar;
use curve25519_dalek::traits::Identity;
use rand::RngExt;
use sha2::{Digest, Sha512};

/// `kSpakeMSmallPrecomp` 首点（x||y）的 ed25519 压缩形式。
const M_COMPRESSED: [u8; 32] = [
    0x5a, 0xda, 0x7e, 0x4b, 0xf6, 0xdd, 0xd9, 0xad, 0xb6, 0x62, 0x6d, 0x32, 0x13, 0x1c, 0x6b, 0x5c,
    0x51, 0xa1, 0xe3, 0x47, 0xa3, 0x47, 0x8f, 0x53, 0xcf, 0xcf, 0x44, 0x1b, 0x88, 0xee, 0xd1, 0x2e,
];

/// `kSpakeNSmallPrecomp` 首点（x||y）的 ed25519 压缩形式。
const N_COMPRESSED: [u8; 32] = [
    0x10, 0xe3, 0xdf, 0x0a, 0xe3, 0x7d, 0x8e, 0x7a, 0x99, 0xb5, 0xfe, 0x74, 0xb4, 0x46, 0x72, 0x10,
    0x3d, 0xbd, 0xdc, 0xbd, 0x06, 0xaf, 0x68, 0x0d, 0x71, 0x32, 0x9a, 0x11, 0x69, 0x3b, 0xc7, 0x78,
];

/// edwards25519 主子群的阶 `l`（小端，即 `kOrder`）。
const ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// 与 C 的 `sizeof(kClientName)` 一致：包含结尾 NUL。
const CLIENT_NAME: &[u8] = b"adb pair client\0";
const SERVER_NAME: &[u8] = b"adb pair server\0";

/// 配对中的角色：host 是 alice，设备是 bob。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Client,
    Server,
}

fn m_point() -> EdwardsPoint {
    CompressedEdwardsY(M_COMPRESSED)
        .decompress()
        .expect("SPAKE2 M 是合法的 edwards25519 点")
}

fn n_point() -> EdwardsPoint {
    CompressedEdwardsY(N_COMPRESSED)
        .decompress()
        .expect("SPAKE2 N 是合法的 edwards25519 点")
}

/// 256 位小端加法（丢弃溢出），对应 C 里的 `scalar_add`。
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

/// 256 位小端左移 1 位，对应 C 里的 `scalar_double`。
fn shl1(a: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut carry = 0u8;
    for i in 0..32 {
        out[i] = (a[i] << 1) | carry;
        carry = a[i] >> 7;
    }
    out
}

/// 256 位小端左移 3 位，对应 C 里的 `left_shift_3`（高 3 位被丢弃）。
fn left_shift_3(a: &mut [u8; 32]) {
    let mut carry = 0u8;
    for byte in a.iter_mut() {
        let next = *byte >> 5;
        *byte = (*byte << 3) | carry;
        carry = next;
    }
}

/// 非模标量乘点：对应 `ge_scalarmult`，按 256 位逐位处理。
/// 与 `Scalar` 乘法不同，这里不会先把标量归约到 `l`——SPAKE2 的 mask 点
/// 带小阶分量，归约会改变结果。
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

/// 一次 SPAKE2 交换的状态机（与 `SPAKE2_CTX` 对应）。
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
    /// 创建上下文并生成自己的消息（对应 `SPAKE2_generate_msg`）。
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

        // password_scalar = hash mod l，再做小阶修补（把低 3 位清零）。
        // C 版通过「加上 l 的 1/2/4 倍」实现；这里逐位复刻同一过程，
        // 因为 mask 点含小阶分量，必须保持 256 位原值而非归约值。
        let mut password_scalar = Scalar::from_bytes_mod_order_wide(&password_hash).to_bytes();
        let mut order = ORDER;
        for bit in 0..3 {
            if password_scalar[0] & (1 << bit) != 0 {
                password_scalar = add256(&password_scalar, &order);
            }
            order = shl1(&order);
        }

        // P = private_key * B，mask = password_scalar * (M|N)，P* = P + mask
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

    /// 用固定私钥构造（仅测试用，便于与独立实现逐字节比对）。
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

    /// 自己的公钥消息（32 字节）。
    pub fn msg(&self) -> &[u8; 32] {
        &self.my_msg
    }

    /// 处理对端消息并导出 64 字节密钥材料（对应 `SPAKE2_process_msg`）。
    pub fn finish(self, their_msg: &[u8; 32]) -> Option<[u8; 64]> {
        let q_star = CompressedEdwardsY(*their_msg).decompress()?;

        // 用同一个 password_scalar 去掉对端的 mask：对端用的点与自己的相反。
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
        // 名字顺序固定为 client 在前（bob 侧交换）。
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
        // 若常量抄错，解压会失败——这是最容易出错的一步。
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
        assert_eq!(a_key, b_key, "相同密码必须导出相同密钥");
    }

    #[test]
    fn different_password_yields_different_key() {
        let alice = Spake2::new(Role::Client, b"111111");
        let bob = Spake2::new(Role::Server, b"222222");
        let (a_msg, b_msg) = (*alice.msg(), *bob.msg());
        let a_key = alice.finish(&b_msg).unwrap();
        let b_key = bob.finish(&a_msg).unwrap();
        assert_ne!(a_key, b_key, "密码不同时不应导出相同密钥");
    }

    #[test]
    fn message_is_deterministic_shape() {
        // 每次生成的消息不同（随机私钥），但长度固定 32。
        let a = Spake2::new(Role::Client, b"x");
        let b = Spake2::new(Role::Client, b"x");
        assert_eq!(a.msg().len(), 32);
        assert_ne!(a.msg(), b.msg(), "私钥随机，消息不应相同");
    }

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn matches_independent_python_reference() {
        // 由 /tmp/spake_ref.py（教科书 ed25519 公式的独立实现）生成。
        // 若这里失败，说明点运算/M 与 N/密码标量处理与参考实现不一致。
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
        // 复刻 C 的断言：修补后低 3 位必须为 0。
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
        assert_eq!(ap, alice_pub, "mul_base_clamped 与 RFC 7748 不符");

        let bp = MontgomeryPoint::mul_base_clamped(bob_priv).to_bytes();
        assert_eq!(bp, bob_pub, "bob 公钥不符");

        let s1 = MontgomeryPoint(bob_pub).mul_clamped(alice_priv).to_bytes();
        assert_eq!(s1, shared, "共享密钥不符（mul_clamped 语义错误）");
    }
}
