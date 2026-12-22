//! A minimal TLS 1.3 client, serving only ADB pairing.
//!
//! AOSP's pairing handshake is fixed: TLS 1.3, mutual certificates, and the server does **not**
//! verify the peer (`SetCertVerifyCallback` always returns 1). So this implementation skips
//! chain validation, SNI/ALPN, resumption and KeyUpdate, covering only the subset needed here:
//!
//! * one cipher suite: `TLS_AES_128_GCM_SHA256`;
//! * one key exchange: x25519;
//! * client certificate authentication (RSA-PSS-SHA256);
//! * RFC 5705 channel-binding export (AOSP binds the TLS channel into the SPAKE2 password).
//!
//! A self-contained TLS is intentional: `ring`/`aws-lc` need a C toolchain and `rustls` does not
//! support mutual self-signed certificates without a CA; this client needs only ~600 lines.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use curve25519_dalek::montgomery::MontgomeryPoint;
use rsa::RsaPrivateKey;
use rsa::pss::SigningKey as PssSigningKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use sha2::{Digest, Sha256};

use crate::crypto::aes_gcm::Aes128Gcm;
use crate::error::{Context, Result};

mod keys;
mod transport;
use keys::*;
pub use transport::{TlsReadHalf, TlsWriteHalf};

const TLS_AES_128_GCM_SHA256: u16 = 0x1301;
const GROUP_X25519: u16 = 0x001d;
const SIG_RSA_PSS_RSAE_SHA256: u16 = 0x0804;
const SIG_RSA_PKCS1_SHA256: u16 = 0x0401;

/// Handshake message types.
const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
const HS_CERTIFICATE: u8 = 11;
const HS_CERTIFICATE_REQUEST: u8 = 13;
const HS_CERTIFICATE_VERIFY: u8 = 15;
const HS_FINISHED: u8 = 20;

/// One TLS record (after decryption): content + inner type.
struct Record {
    inner_type: u8,
    content: Vec<u8>,
}

pub struct TlsClient {
    tcp: TcpStream,
    /// Handshake bytes already extracted from records but not yet consumed.
    pending: Vec<u8>,
    transcript: Sha256,

    client_key: [u8; 16],
    client_iv: [u8; 12],
    client_seq: u64,
    server_key: [u8; 16],
    server_iv: [u8; 12],
    server_seq: u64,

    exporter_master: [u8; 32],
    /// Whether the handshake finished (reads/writes are application data afterwards).
    established: bool,
}

impl TlsClient {
    /// Connect and complete the handshake. `cert_der` / `key` are the throwaway client certificate.
    pub fn connect(addr: &str, cert_der: &[u8], key: &RsaPrivateKey) -> Result<Self> {
        // AOSP PairingClient uses a 10-second TCP connect timeout.
        let tcp = connect_with_timeout(addr, Duration::from_secs(10))
            .context("failed to connect to the pairing port")?;
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(Duration::from_secs(30))).ok();
        let tls = Self::connect_stream(tcp, cert_der, key)?;
        tls.tcp.set_read_timeout(None).ok();
        Ok(tls)
    }

    /// Complete the TLS 1.3 handshake on an existing TCP stream (used both by pairing and by
    /// STLS wireless-debugging connections, where the host comes back from `A_STLS`).
    pub fn connect_stream(tcp: TcpStream, cert_der: &[u8], key: &RsaPrivateKey) -> Result<Self> {
        let mut tls = Self {
            tcp,
            pending: Vec::new(),
            transcript: Sha256::new(),
            client_key: [0; 16],
            client_iv: [0; 12],
            client_seq: 0,
            server_key: [0; 16],
            server_iv: [0; 12],
            server_seq: 0,
            exporter_master: [0; 32],
            established: false,
        };
        tls.handshake(cert_der, key)?;
        tls.established = true;
        Ok(tls)
    }

    /// Split the established TLS session into a blocking reader and writer (ADB over TLS).
    pub fn into_halves(self) -> Result<(TlsReadHalf, TlsWriteHalf)> {
        let write_tcp = self.tcp.try_clone().context("clone TLS socket")?;
        let read = TlsReadHalf {
            tcp: self.tcp,
            key: self.server_key,
            iv: self.server_iv,
            seq: self.server_seq,
            pending: self.pending,
        };
        let write = TlsWriteHalf {
            tcp: write_tcp,
            key: self.client_key,
            iv: self.client_iv,
            seq: self.client_seq,
        };
        Ok((read, write))
    }

    /// Bound later pairing reads (SPAKE2/PeerInfo exchange) so a dead peer cannot hang forever.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) {
        let _ = self.tcp.set_read_timeout(timeout);
    }

    fn handshake(&mut self, cert_der: &[u8], key: &RsaPrivateKey) -> Result<()> {
        // ---- ClientHello ----
        let mut sk = [0u8; 32];
        rand::RngExt::fill(&mut rand::rng(), &mut sk);
        let pubkey = MontgomeryPoint::mul_base_clamped(sk).to_bytes();

        let mut random = [0u8; 32];
        rand::RngExt::fill(&mut rand::rng(), &mut random);
        let mut session_id = [0u8; 32];
        rand::RngExt::fill(&mut rand::rng(), &mut session_id);

        let client_hello = build_client_hello(&random, &session_id, &pubkey);
        if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
            eprintln!(
                "[tls] ClientHello {} bytes: {}",
                client_hello.len(),
                hex(&client_hello)
            );
        }
        self.transcript.update(&client_hello);
        self.send_plain(22, &client_hello)?;

        // ---- ServerHello ----
        let (typ, sh) = self.next_handshake()?;
        if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
            eprintln!("[tls] got handshake type={typ} len={}", sh.len());
        }
        if typ != HS_SERVER_HELLO {
            crate::bail!("TLS: expected ServerHello, got type={typ}");
        }
        self.transcript.update(&sh);
        let peer_pub = parse_server_hello(&sh[4..])?;
        let ecdhe = peer_pub.mul_clamped(sk).to_bytes();

        // ---- handshake keys ----
        // RFC 8446's `HKDF-Extract(0, 0)`: both zeros are **HashLen zero bytes**
        // (not an empty string; the RFC 8448 early_secret vector confirms this).
        let zeros = [0u8; 32];
        let empty_hash = Sha256::digest([]);
        let early = hkdf_extract(&[], &zeros);
        let derived = expand_label(&early, "derived", &empty_hash, 32);
        let hs_secret = hkdf_extract(&derived, &ecdhe);
        let th = self.transcript.clone().finalize();
        let c_hs = derive_secret(&hs_secret, "c hs traffic", &th);
        let s_hs = derive_secret(&hs_secret, "s hs traffic", &th);

        if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
            eprintln!("[tls] sk={}", hex(&sk));
            eprintln!("[tls] peer_pub={}", hex(&peer_pub.to_bytes()));
            eprintln!("[tls] sh={}", hex(&sh));
            eprintln!("[tls] ecdhe={}", hex(&ecdhe));
            eprintln!("[tls] s_hs={}", hex(&s_hs));
            eprintln!("[tls] th={}", hex(&th));
        }
        self.client_key = key_of(&c_hs);
        self.client_iv = iv_of(&c_hs);
        self.server_key = key_of(&s_hs);
        self.server_iv = iv_of(&s_hs);
        self.client_seq = 0;
        self.server_seq = 0;

        // ---- encrypted handshake ----
        let mut cert_requested = false;
        loop {
            let (typ, msg) = self.next_handshake()?;
            let body = &msg[4..];
            if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
                eprintln!("[tls] encrypted handshake type={typ} len={}", body.len());
            }
            match typ {
                HS_ENCRYPTED_EXTENSIONS => self.transcript.update(&msg),
                HS_CERTIFICATE_REQUEST => {
                    cert_requested = true;
                    self.transcript.update(&msg);
                }
                HS_CERTIFICATE => self.transcript.update(&msg),
                HS_CERTIFICATE_VERIFY => {
                    // The server certificate is self-signed and unverified; the message only feeds the transcript.
                    self.transcript.update(&msg);
                }
                HS_FINISHED => {
                    let th = self.transcript.clone().finalize();
                    let finished_key = expand_label(&s_hs, "finished", &[], 32);
                    let expected = hmac(&finished_key, &th);
                    if body.len() != expected.len() || body != expected.as_slice() {
                        crate::bail!("TLS: server Finished verification failed");
                    }
                    self.transcript.update(&msg);
                    break;
                }
                other => crate::bail!("TLS: unknown handshake message type={other}"),
            }
        }

        // ---- application traffic keys (split at server Finished) ----
        let th2 = self.transcript.clone().finalize();
        let derived2 = expand_label(&hs_secret, "derived", &empty_hash, 32);
        let master = hkdf_extract(&derived2, &zeros);
        let c_ap = derive_secret(&master, "c ap traffic", &th2);
        let s_ap = derive_secret(&master, "s ap traffic", &th2);
        self.exporter_master = derive_secret(&master, "exp master", &th2);
        if std::env::var_os("ADB_RS_TLS_DEBUG").is_some() {
            eprintln!("[tls] s_ap={}", hex(&s_ap));
            eprintln!("[tls] c_ap={}", hex(&c_ap));
            eprintln!("[tls] ems={}", hex(&self.exporter_master));
        }

        // Finish sending the client handshake tail (with handshake keys) before switching writes to app keys.
        let c_hs_key = self.client_key;
        let c_hs_iv = self.client_iv;
        if cert_requested {
            self.send_handshake_encrypted(HS_CERTIFICATE, &build_certificate(cert_der))?;
            let th_cert = self.transcript.clone().finalize();
            let signed = build_cert_verify_input(&th_cert);
            let signing = PssSigningKey::<Sha256>::new(key.clone());
            let sig = signing
                .try_sign_with_rng(&mut rand::rng(), &signed)
                .context("TLS: CertificateVerify signing failed")?;
            self.send_handshake_encrypted(
                HS_CERTIFICATE_VERIFY,
                &build_cert_verify(&sig.to_vec()),
            )?;
        }
        let th_fin = self.transcript.clone().finalize();
        let c_fin_key = expand_label(&c_hs, "finished", &[], 32);
        self.send_handshake_encrypted(HS_FINISHED, &hmac(&c_fin_key, &th_fin))?;

        // All subsequent records use application traffic keys.
        self.client_key = key_of(&c_ap);
        self.client_iv = iv_of(&c_ap);
        self.server_key = key_of(&s_ap);
        self.server_iv = iv_of(&s_ap);
        self.client_seq = 0;
        self.server_seq = 0;
        let _ = (c_hs_key, c_hs_iv);
        Ok(())
    }

    /// RFC 5705 / TLS 1.3 channel-binding export (AOSP appends 64 bytes to the SPAKE2 password).
    pub fn export_keying_material(&self, len: usize) -> Vec<u8> {
        // BoringSSL `tls13_export_keying_material` (ssl/tls13_enc.cc) is **two layers**:
        //   1) derived = hkdf_expand_label(exporter_secret, app_label,
        //                                  Hash("") /* export_context */, 32)
        //   2) out     = hkdf_expand_label(derived, "exporter",
        //                                  Hash(context), len)
        //
        // Key point: AOSP's `TlsConnectionImpl::ExportKeyingMaterial` calls
        //   SSL_export_keying_material(ssl, out, len, "adb-label",
        //                              sizeof("adb-label"), nullptr, 0, false)
        // Here `sizeof("adb-label") == 10`, **including the trailing NUL**; BoringSSL passes
        // it through as std::string_view(label, label_len), so the first-layer label is
        // actually "adb-label\0" (10 bytes), neither empty nor 9 bytes.
        // An empty label previously produced a completely different exporter; that was the
        // root cause of mismatched SPAKE2 key material and the device's `Failed to decrypt`.
        // With use_context=false BoringSSL empties the context, so both contexts are Hash("").
        derive_exporter(&self.exporter_master, len)
    }

    // ---- record layer ----

    fn send_plain(&mut self, typ: u8, payload: &[u8]) -> Result<()> {
        let mut rec = Vec::with_capacity(payload.len() + 5);
        rec.push(typ);
        rec.extend_from_slice(&[0x03, 0x03]);
        rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        rec.extend_from_slice(payload);
        self.tcp
            .write_all(&rec)
            .context("TLS: failed to send record")
    }

    fn send_encrypted(&mut self, inner_type: u8, content: &[u8]) -> Result<()> {
        let mut plain = content.to_vec();
        plain.push(inner_type);
        let nonce = make_nonce(&self.client_iv, self.client_seq);
        let cipher = Aes128Gcm::new(&self.client_key);
        // TLS 1.3 AEAD **AAD is the 5-byte record header** (RFC 8446 §5.2);
        // an empty AAD makes the peer report InvalidTag.
        let ct_len = plain.len() + 16;
        let aad = [23u8, 0x03, 0x03, (ct_len >> 8) as u8, ct_len as u8];
        let ct = cipher.encrypt(&nonce, &aad, &plain);
        self.client_seq += 1;

        let mut rec = Vec::with_capacity(ct.len() + 5);
        rec.push(23);
        rec.extend_from_slice(&[0x03, 0x03]);
        rec.extend_from_slice(&(ct.len() as u16).to_be_bytes());
        rec.extend_from_slice(&ct);
        self.tcp
            .write_all(&rec)
            .context("TLS: failed to send encrypted record")
    }

    fn send_handshake_encrypted(&mut self, typ: u8, body: &[u8]) -> Result<()> {
        let mut msg = Vec::with_capacity(body.len() + 4);
        msg.push(typ);
        msg.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        msg.extend_from_slice(body);
        self.transcript.update(&msg);
        self.send_encrypted(22, &msg)
    }

    fn read_record(&mut self) -> Result<Record> {
        let mut hdr = [0u8; 5];
        self.tcp
            .read_exact(&mut hdr)
            .context("TLS: failed to read record header")?;
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.tcp
            .read_exact(&mut payload)
            .context("TLS: failed to read record body")?;

        match hdr[0] {
            20 => Ok(Record {
                inner_type: 20,
                content: payload,
            }),
            22 => Ok(Record {
                inner_type: 22,
                content: payload,
            }),
            23 => {
                let nonce = make_nonce(&self.server_iv, self.server_seq);
                let cipher = Aes128Gcm::new(&self.server_key);
                let aad = [hdr[0], hdr[1], hdr[2], hdr[3], hdr[4]];
                let mut pt = cipher.decrypt(&nonce, &aad, &payload).ok_or_else(|| {
                    crate::anyhow!("TLS: record decryption failed (key mismatch)")
                })?;
                self.server_seq += 1;
                // inner = content || type [|| zeros]
                //
                // Do **not** strip all trailing zeros: BoringSSL sends no padding, and the content
                // itself may legitimately end with 0x00 (common in DER for certificates/signatures). Stripping
                // would truncate the handshake message and desynchronise the transcript -- the TLS handshake
                // still succeeds (Finished only covers the transcript up to ServerHello),
                // but the exporter/application keys are then wrong.
                let inner_type = pt
                    .pop()
                    .ok_or_else(|| crate::anyhow!("TLS: empty plaintext record"))?;
                Ok(Record {
                    inner_type,
                    content: pt,
                })
            }
            21 => {
                let level = payload.first().copied().unwrap_or(0);
                let desc = payload.get(1).copied().unwrap_or(0);
                crate::bail!("TLS: peer alert level={level} description={desc}")
            }
            other => crate::bail!("TLS: unknown record type {other}"),
        }
    }

    /// Take the next handshake message (skipping ChangeCipherSpec automatically).
    fn next_handshake(&mut self) -> Result<(u8, Vec<u8>)> {
        loop {
            if self.pending.len() >= 4 {
                let len = u32::from_be_bytes([0, self.pending[1], self.pending[2], self.pending[3]])
                    as usize;
                if self.pending.len() >= 4 + len {
                    // Return the **complete** message (including the 4-byte header): the TLS 1.3 transcript
                    // covers the whole handshake message, so a missing header breaks key derivation.
                    let full = self.pending[..4 + len].to_vec();
                    self.pending.drain(..4 + len);
                    return Ok((full[0], full));
                }
            }
            let rec = self.read_record()?;
            match rec.inner_type {
                20 => continue,
                22 => self.pending.extend_from_slice(&rec.content),
                other => crate::bail!("TLS: unexpected record type {other} during handshake"),
            }
        }
    }

    // ---- application data ----

    /// Read exactly `buf.len()` bytes (pairing messages are fixed-size; same semantics as `TlsConnection::ReadFully`).
    pub fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut filled = 0;
        while filled < buf.len() {
            if !self.pending.is_empty() {
                let n = (buf.len() - filled).min(self.pending.len());
                buf[filled..filled + n].copy_from_slice(&self.pending[..n]);
                self.pending.drain(..n);
                filled += n;
                continue;
            }
            let rec = self.read_record()?;
            match rec.inner_type {
                23 => self.pending.extend_from_slice(&rec.content),
                21 => crate::bail!("TLS: peer sent an alert"),
                22 => continue,
                other => {
                    crate::bail!("TLS: unexpected record type {other} during application data")
                }
            }
        }
        Ok(())
    }

    /// Send application data.
    pub fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.send_encrypted(23, data)
    }

    pub fn shutdown(&mut self) {
        let _ = self.tcp.shutdown(std::net::Shutdown::Both);
    }
}

fn connect_with_timeout(addr: &str, timeout: Duration) -> Result<TcpStream> {
    let mut last_err = None;
    for sa in addr
        .to_socket_addrs()
        .map_err(|e| crate::anyhow!("cannot resolve '{addr}': {e}"))?
    {
        match TcpStream::connect_timeout(&sa, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(e) => crate::anyhow!("{e}"),
        None => crate::anyhow!("no address found for '{addr}'"),
    })
}

// ---- encoding helpers ----

fn build_client_hello(random: &[u8; 32], session_id: &[u8; 32], pubkey: &[u8; 32]) -> Vec<u8> {
    let mut exts = Vec::new();

    // supported_versions: `ProtocolVersion versions<2..254>` -- note the length prefix is
    // **1 byte** (max 254); writing 2 bytes makes BoringSSL report decode_error.
    let mut sv = Vec::new();
    sv.push(2);
    sv.extend_from_slice(&0x0304u16.to_be_bytes());
    push_ext(&mut exts, 0x002b, &sv);

    // supported_groups: [x25519]
    let mut sg = Vec::new();
    sg.extend_from_slice(&2u16.to_be_bytes());
    sg.extend_from_slice(&GROUP_X25519.to_be_bytes());
    push_ext(&mut exts, 0x000a, &sg);

    // signature_algorithms
    let mut sa = Vec::new();
    sa.extend_from_slice(&4u16.to_be_bytes());
    sa.extend_from_slice(&SIG_RSA_PSS_RSAE_SHA256.to_be_bytes());
    sa.extend_from_slice(&SIG_RSA_PKCS1_SHA256.to_be_bytes());
    push_ext(&mut exts, 0x000d, &sa);

    // key_share: one x25519 share
    let mut ks = Vec::new();
    ks.extend_from_slice(&36u16.to_be_bytes());
    ks.extend_from_slice(&GROUP_X25519.to_be_bytes());
    ks.extend_from_slice(&32u16.to_be_bytes());
    ks.extend_from_slice(pubkey);
    push_ext(&mut exts, 0x0033, &ks);

    let mut body = Vec::new();
    body.extend_from_slice(&[0x03, 0x03]); // legacy_version
    body.extend_from_slice(random);
    body.push(32);
    body.extend_from_slice(session_id);
    body.extend_from_slice(&2u16.to_be_bytes());
    body.extend_from_slice(&TLS_AES_128_GCM_SHA256.to_be_bytes());
    body.push(1);
    body.push(0); // null compression
    body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    body.extend_from_slice(&exts);

    let mut msg = Vec::with_capacity(body.len() + 4);
    msg.push(HS_CLIENT_HELLO);
    msg.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
    msg.extend_from_slice(&body);
    msg
}

fn push_ext(out: &mut Vec<u8>, typ: u16, data: &[u8]) {
    out.extend_from_slice(&typ.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

fn parse_server_hello(body: &[u8]) -> Result<MontgomeryPoint> {
    // skip legacy_version(2) + random(32)
    let mut pos = 34;
    let sid_len = *body
        .get(pos)
        .ok_or_else(|| crate::anyhow!("TLS: truncated ServerHello"))? as usize;
    pos += 1 + sid_len;
    // cipher_suite(2) + compression(1)
    let cipher = u16::from_be_bytes([
        *body
            .get(pos)
            .ok_or_else(|| crate::anyhow!("TLS: truncated ServerHello"))?,
        *body
            .get(pos + 1)
            .ok_or_else(|| crate::anyhow!("TLS: truncated ServerHello"))?,
    ]);
    if cipher != TLS_AES_128_GCM_SHA256 {
        crate::bail!("TLS: server selected unsupported cipher {cipher:#06x}");
    }
    pos += 3;
    let ext_total = u16::from_be_bytes([
        *body
            .get(pos)
            .ok_or_else(|| crate::anyhow!("TLS: truncated ServerHello"))?,
        *body
            .get(pos + 1)
            .ok_or_else(|| crate::anyhow!("TLS: truncated ServerHello"))?,
    ]) as usize;
    pos += 2;
    let end = pos + ext_total;

    while pos + 4 <= end {
        let typ = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        let data = body
            .get(pos..pos + len)
            .ok_or_else(|| crate::anyhow!("TLS: extension out of bounds"))?;
        pos += len;
        if typ == 0x0033 {
            // key_share: group(2) + len(2) + pubkey
            let group = u16::from_be_bytes([data[0], data[1]]);
            if group != GROUP_X25519 {
                crate::bail!("TLS: server selected unsupported group {group:#06x}");
            }
            let klen = u16::from_be_bytes([data[2], data[3]]) as usize;
            if klen != 32 {
                crate::bail!("TLS: unexpected x25519 public key length {klen}");
            }
            let mut pk = [0u8; 32];
            pk.copy_from_slice(&data[4..36]);
            return Ok(MontgomeryPoint(pk));
        }
    }
    crate::bail!("TLS: ServerHello is missing key_share")
}

fn build_certificate(cert_der: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(0); // certificate_request_context length = 0
    let entry_len = cert_der.len() + 5; // cert(3+len) + ext(2)
    body.extend_from_slice(&((entry_len) as u32).to_be_bytes()[1..]);
    body.extend_from_slice(&(cert_der.len() as u32).to_be_bytes()[1..]);
    body.extend_from_slice(cert_der);
    body.extend_from_slice(&0u16.to_be_bytes()); // no extensions
    body
}

fn build_cert_verify_input(transcript_hash: &[u8]) -> Vec<u8> {
    let mut v = vec![0x20u8; 64];
    v.extend_from_slice(b"TLS 1.3, client CertificateVerify");
    v.push(0);
    v.extend_from_slice(transcript_hash);
    v
}

fn build_cert_verify(sig: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&SIG_RSA_PSS_RSAE_SHA256.to_be_bytes());
    v.extend_from_slice(&(sig.len() as u16).to_be_bytes());
    v.extend_from_slice(sig);
    v
}

#[cfg(test)]
mod tests;
