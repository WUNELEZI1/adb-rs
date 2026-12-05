//! 无线调试配对（Android 11+ `adb pair`）。
//!
//! 协议分两层（见 AOSP `adb/pairing_connection/`）：
//! 1. **TLS 1.3**：双方各用一次性自签证书，服务端不校验对端证书；
//! 2. **SPAKE2 + AES-128-GCM**：密码是配对码，TLS 导出密钥（RFC 5705）
//!    追加到密码后，抵御中间人。

pub mod packet;
pub mod spake2;
pub mod tls;
pub mod x509;

use std::io::Write as _;

use crate::auth::AuthKey;
use crate::error::{Context, Result};
use packet::{
    PEER_INFO_SIZE, PEER_RSA_PUB_KEY, PairingCipher, TYPE_PEER_INFO, TYPE_SPAKE2_MSG,
    build_peer_info, decode_header, encode_header, parse_peer_info,
};
use spake2::{Role, Spake2};
use tls::TlsClient;

/// `adb pair <host:port> <code>`。
///
/// 成功后设备会保存我们的 ADB 公钥，随后 `connect` 不再需要授权弹窗。
pub fn run(host_port: &str, code: &str) -> Result<()> {
    if code.is_empty() {
        crate::bail!("配对码不能为空");
    }
    // 交给设备的是 adb-rs 的**长期**公钥（不是一次性 TLS 证书的公钥），
    // 这样配对完成后 `connect` 能直接用同一把密钥通过认证。
    let auth = AuthKey::load_or_generate(&crate::utils::adb_key_path())?;

    // TLS 用一次性自签证书；服务端不校验它。
    let (cert_der, tls_key) = x509::self_signed("adb-rs-pair")?;
    let mut tls = TlsClient::connect(host_port, &cert_der, &tls_key)?;

    // 通道绑定：把 TLS 导出的 64 字节追加到配对码后面作为 SPAKE2 密码。
    let exporter = tls.export_keying_material(64);
    if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
        let hex: String = exporter.iter().map(|b| format!("{b:02x}")).collect();
        eprintln!("[pair] exporter={hex}");
    }
    // 密码 = 配对码 + TLS 通道绑定（RFC 5705 exporter，64 字节）。
    // 这是 AOSP `PairingConnectionCtx::SetupTlsConnection` 的做法。
    let mut password = code.as_bytes().to_vec();
    password.extend_from_slice(&exporter);

    let spake = Spake2::new(Role::Client, &password);

    // 交换 SPAKE2 消息（双方都是先写后读）。
    tls.write_all(&encode_header(TYPE_SPAKE2_MSG, 32))?;
    tls.write_all(spake.msg())?;

    let mut hdr = [0u8; 6];
    tls.read_exact(&mut hdr)?;
    let (typ, len) = decode_header(&hdr)?;
    if typ != TYPE_SPAKE2_MSG || len != 32 {
        crate::bail!("配对失败：期待 SPAKE2 消息，收到 type={typ} len={len}");
    }
    let mut their = [0u8; 32];
    tls.read_exact(&mut their)?;
    let key_material = spake
        .finish(&their)
        .ok_or_else(|| crate::anyhow!("配对失败：对端 SPAKE2 消息非法"))?;

    let mut cipher = PairingCipher::new(&key_material)?;

    // 发送我们的公钥（ADB 公钥格式：base64 + user@host）。
    let info = build_peer_info(PEER_RSA_PUB_KEY, auth.public_key_string.as_bytes())?;
    let ct = cipher.encrypt(&info)?;
    tls.write_all(&encode_header(TYPE_PEER_INFO, ct.len()))?;
    tls.write_all(&ct)?;

    // 读设备的 PeerInfo（含设备 GUID）。
    tls.read_exact(&mut hdr)?;
    let (typ, len) = decode_header(&hdr)?;
    if typ != TYPE_PEER_INFO || len != PEER_INFO_SIZE + 16 {
        crate::bail!(
            "配对失败：期待 PEER_INFO({})，收到 type={typ} len={len}",
            PEER_INFO_SIZE + 16
        );
    }
    let mut body = vec![0u8; len];
    tls.read_exact(&mut body)?;
    let plain = cipher
        .decrypt(&body)
        .context("配对失败：设备回包无法解密")?;
    let (_, guid) = parse_peer_info(&plain);
    tls.shutdown();

    let guid = String::from_utf8_lossy(&guid);
    println!("Successfully paired to {host_port} [guid={guid}]");
    let _ = std::io::stdout().flush();
    Ok(())
}
