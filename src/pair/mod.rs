//! Wireless debugging pairing (Android 11+ `adb pair`).
//!
//! The protocol has two layers (see AOSP `adb/pairing_connection/`):
//! 1. **TLS 1.3**: both sides use throwaway self-signed certificates; the server does not verify the peer;
//! 2. **SPAKE2 + AES-128-GCM**: the password is the pairing code with the TLS exporter (RFC 5705)
//!    appended, defeating man-in-the-middle attacks.

pub mod packet;
pub mod spake2;
pub mod tls;
pub mod x509;

use std::io::Write as _;

use crate::auth::AuthKey;
use crate::error::{Context, Result};
use packet::{
    PEER_DEVICE_GUID, PEER_INFO_SIZE, PEER_RSA_PUB_KEY, PairingCipher, TYPE_PEER_INFO,
    TYPE_SPAKE2_MSG, build_peer_info, decode_header, encode_header, parse_peer_info,
};
use spake2::{Role, Spake2};
use tls::TlsClient;

/// `adb pair <host:port> <code>`.
///
/// On success the device stores our ADB public key, so later `connect` calls need no prompt.
pub fn run(host_port: &str, code: &str) -> Result<()> {
    if code.is_empty() {
        crate::bail!("pairing code must not be empty");
    }
    // We hand the device adb-rs's **long-lived** public key (not the throwaway TLS key),
    // so `connect` authenticates with the same key after pairing.
    let auth = AuthKey::load_or_generate(&crate::utils::adb_key_path())?;

    // TLS uses a throwaway self-signed certificate, which the server does not verify.
    let (cert_der, tls_key) = x509::self_signed("adb-rs-pair")?;
    let mut tls = TlsClient::connect(host_port, &cert_der, &tls_key)?;
    tls.set_read_timeout(Some(std::time::Duration::from_secs(30)));

    // Channel binding: append the 64 TLS-exported bytes to the pairing code as the SPAKE2 password.
    let exporter = tls.export_keying_material(64);
    if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
        let hex: String = exporter.iter().map(|b| format!("{b:02x}")).collect();
        eprintln!("[pair] exporter={hex}");
    }
    // Password = pairing code + TLS channel binding (RFC 5705 exporter, 64 bytes).
    // This mirrors AOSP `PairingConnectionCtx::SetupTlsConnection`.
    let mut password = code.as_bytes().to_vec();
    password.extend_from_slice(&exporter);

    let spake = Spake2::new(Role::Client, &password);

    // Exchange SPAKE2 messages (both sides write first, then read).
    tls.write_all(&encode_header(TYPE_SPAKE2_MSG, 32))?;
    tls.write_all(spake.msg())?;

    let mut hdr = [0u8; 6];
    tls.read_exact(&mut hdr)?;
    let (typ, len) = decode_header(&hdr)?;
    if typ != TYPE_SPAKE2_MSG || len != 32 {
        crate::bail!("pairing failed: expected SPAKE2 message, got type={typ} len={len}");
    }
    let mut their = [0u8; 32];
    tls.read_exact(&mut their)?;
    let key_material = spake
        .finish(&their)
        .ok_or_else(|| crate::anyhow!("pairing failed: invalid peer SPAKE2 message"))?;

    let mut cipher = PairingCipher::new(&key_material)?;

    // Send our public key (ADB key format: base64 + user@host).
    let info = build_peer_info(PEER_RSA_PUB_KEY, auth.public_key_string.as_bytes())?;
    let ct = cipher.encrypt(&info)?;
    tls.write_all(&encode_header(TYPE_PEER_INFO, ct.len()))?;
    tls.write_all(&ct)?;

    // Read the device PeerInfo (includes the device GUID).
    tls.read_exact(&mut hdr)?;
    let (typ, len) = decode_header(&hdr)?;
    if typ != TYPE_PEER_INFO || len != PEER_INFO_SIZE + 16 {
        crate::bail!(
            "pairing failed: expected PEER_INFO({}), got type={typ} len={len}",
            PEER_INFO_SIZE + 16
        );
    }
    let mut body = vec![0u8; len];
    tls.read_exact(&mut body)?;
    let plain = cipher
        .decrypt(&body)
        .context("pairing failed: cannot decrypt the device response")?;
    let (peer_type, guid) = parse_peer_info(&plain);
    if peer_type != PEER_DEVICE_GUID {
        crate::bail!(
            "pairing failed: device returned PeerInfo type {peer_type}, expected GUID ({PEER_DEVICE_GUID})"
        );
    }
    tls.shutdown();

    let guid = String::from_utf8_lossy(&guid);
    println!("Successfully paired to {host_port} [guid={guid}]");
    let _ = std::io::stdout().flush();
    Ok(())
}
