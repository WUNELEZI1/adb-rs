//! 极简 TLS 1.3 客户端，只为 ADB 配对服务。
//!
//! AOSP 的配对握手固定为：TLS 1.3、双向证书、服务端**不校验**对端证书
//! （`SetCertVerifyCallback` 恒返回 1）。因此这里不实现证书链验证、不做
//! SNI/ALPN、不支持会话恢复或 KeyUpdate，只覆盖这条连接需要的子集：
//!
//! * 一个 cipher suite：`TLS_AES_128_GCM_SHA256`；
//! * 一组密钥交换：x25519；
//! * 客户端证书认证（RSA-PSS-SHA256）；
//! * RFC 5705 通道绑定导出（AOSP 用它把 TLS 通道绑进 SPAKE2 密码）。
//!
//! 自研 TLS 是有意的选择：`ring`/`aws-lc` 需要 C 工具链，`rustls` 不支持
//! 无 CA 的双向自签场景；而这里只需要 client 端 ~600 行。

use std::io::{Read, Write};
use std::net::TcpStream;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use curve25519_dalek::montgomery::MontgomeryPoint;
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rsa::RsaPrivateKey;
use rsa::pss::SigningKey as PssSigningKey;
use rsa::signature::{RandomizedSigner, SignatureEncoding};
use sha2::{Digest, Sha256};

use crate::error::{Context, Result};

const TLS_AES_128_GCM_SHA256: u16 = 0x1301;
const GROUP_X25519: u16 = 0x001d;
const SIG_RSA_PSS_RSAE_SHA256: u16 = 0x0804;
const SIG_RSA_PKCS1_SHA256: u16 = 0x0401;

type HmacSha256 = Hmac<Sha256>;

/// 握手消息类型。
const HS_CLIENT_HELLO: u8 = 1;
const HS_SERVER_HELLO: u8 = 2;
const HS_ENCRYPTED_EXTENSIONS: u8 = 8;
const HS_CERTIFICATE: u8 = 11;
const HS_CERTIFICATE_REQUEST: u8 = 13;
const HS_CERTIFICATE_VERIFY: u8 = 15;
const HS_FINISHED: u8 = 20;

fn hkdf_extract(salt: &[u8], ikm: &[u8]) -> [u8; 32] {
    // HKDF-Extract 就是 HMAC(salt, ikm)；空 salt 按 RFC 5869 用 32 字节零。
    let mut mac = HmacSha256::new_from_slice(if salt.is_empty() { &[0u8; 32] } else { salt })
        .expect("HMAC 接受任意长度密钥");
    mac.update(ikm);
    mac.finalize().into_bytes().into()
}

/// `HKDF-Expand-Label(secret, label, context, len)`。
fn expand_label(secret: &[u8], label: &str, context: &[u8], len: usize) -> Vec<u8> {
    let mut info = Vec::with_capacity(label.len() + context.len() + 12);
    let full = format!("tls13 {label}");
    info.extend_from_slice(&(len as u16).to_be_bytes());
    info.push(full.len() as u8);
    info.extend_from_slice(full.as_bytes());
    info.push(context.len() as u8);
    info.extend_from_slice(context);

    let hk = Hkdf::<Sha256>::from_prk(secret).expect("PRK 长度为 32");
    let mut out = vec![0u8; len];
    hk.expand(&info, &mut out).expect("HKDF 输出长度合法");
    out
}

/// `Derive-Secret`：`transcript_hash` 必须**已经**是 Transcript-Hash 的结果，
/// 这里不能再 hash 一次（否则就是双重 hash）。
fn derive_secret(secret: &[u8], label: &str, transcript_hash: &[u8]) -> [u8; 32] {
    expand_label(secret, label, transcript_hash, 32)
        .try_into()
        .unwrap()
}

/// 一条 TLS 记录（解密后）：内容 + 内层类型。
struct Record {
    inner_type: u8,
    content: Vec<u8>,
}

pub struct TlsClient {
    tcp: TcpStream,
    /// 已从记录里解出但尚未消费的握手字节。
    pending: Vec<u8>,
    transcript: Sha256,

    client_key: [u8; 16],
    client_iv: [u8; 12],
    client_seq: u64,
    server_key: [u8; 16],
    server_iv: [u8; 12],
    server_seq: u64,

    exporter_master: [u8; 32],
    /// 握手是否已完成（之后读写都是应用数据）。
    established: bool,
}

impl TlsClient {
    /// 建立连接并完成握手。`cert_der` / `key` 是这个客户端出示的一次性证书。
    pub fn connect(addr: &str, cert_der: &[u8], key: &RsaPrivateKey) -> Result<Self> {
        let tcp = TcpStream::connect(addr).context("连接配对端口失败")?;
        tcp.set_nodelay(true).ok();
        tcp.set_read_timeout(Some(std::time::Duration::from_secs(15)))
            .ok();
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
        tls.tcp.set_read_timeout(None).ok();
        Ok(tls)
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
            crate::bail!("TLS: 期待 ServerHello，收到 type={typ}");
        }
        self.transcript.update(&sh);
        let peer_pub = parse_server_hello(&sh[4..])?;
        let ecdhe = peer_pub.mul_clamped(sk).to_bytes();

        // ---- 握手密钥 ----
        // RFC 8446 的 `HKDF-Extract(0, 0)`：两个 0 都是 **HashLen 个零字节**
        // （不是空串；RFC 8448 的 early_secret 向量可验证这一点）。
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

        // ---- 加密握手 ----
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
                    // 服务端证书是自签且不被校验的；这里只把消息计入 transcript。
                    self.transcript.update(&msg);
                }
                HS_FINISHED => {
                    let th = self.transcript.clone().finalize();
                    let finished_key = expand_label(&s_hs, "finished", &[], 32);
                    let expected = hmac(&finished_key, &th);
                    if body.len() != expected.len() || body != expected.as_slice() {
                        crate::bail!("TLS: 服务端 Finished 校验失败");
                    }
                    self.transcript.update(&msg);
                    break;
                }
                other => crate::bail!("TLS: 握手阶段收到未知消息 type={other}"),
            }
        }

        // ---- 应用流量密钥（以 server Finished 为分界）----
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

        // 切换写方向为应用密钥之前，先把客户端握手尾部发完（用握手密钥）。
        let c_hs_key = self.client_key;
        let c_hs_iv = self.client_iv;
        if cert_requested {
            self.send_handshake_encrypted(HS_CERTIFICATE, &build_certificate(cert_der))?;
            let th_cert = self.transcript.clone().finalize();
            let signed = build_cert_verify_input(&th_cert);
            let signing = PssSigningKey::<Sha256>::new(key.clone());
            let sig = signing
                .try_sign_with_rng(&mut rand::rng(), &signed)
                .context("TLS: CertificateVerify 签名失败")?;
            self.send_handshake_encrypted(
                HS_CERTIFICATE_VERIFY,
                &build_cert_verify(&sig.to_vec()),
            )?;
        }
        let th_fin = self.transcript.clone().finalize();
        let c_fin_key = expand_label(&c_hs, "finished", &[], 32);
        self.send_handshake_encrypted(HS_FINISHED, &hmac(&c_fin_key, &th_fin))?;

        // 之后所有记录都用应用流量密钥。
        self.client_key = key_of(&c_ap);
        self.client_iv = iv_of(&c_ap);
        self.server_key = key_of(&s_ap);
        self.server_iv = iv_of(&s_ap);
        self.client_seq = 0;
        self.server_seq = 0;
        let _ = (c_hs_key, c_hs_iv);
        Ok(())
    }

    /// RFC 5705 / TLS 1.3 通道绑定导出（AOSP 用 64 字节拼进 SPAKE2 密码）。
    pub fn export_keying_material(&self, len: usize) -> Vec<u8> {
        // BoringSSL `tls13_export_keying_material`（ssl/tls13_enc.cc）是**两层**：
        //   1) derived = hkdf_expand_label(exporter_secret, app_label,
        //                                  Hash("") /* export_context */, 32)
        //   2) out     = hkdf_expand_label(derived, "exporter",
        //                                  Hash(context), len)
        //
        // 关键点：AOSP 的 `TlsConnectionImpl::ExportKeyingMaterial` 调用
        //   SSL_export_keying_material(ssl, out, len, "adb-label",
        //                              sizeof("adb-label"), nullptr, 0, false)
        // 这里 `sizeof("adb-label") == 10`，**包含结尾 NUL**；BoringSSL 用
        // std::string_view(label, label_len) 原样传进去，所以第一层的 label
        // 实际是 "adb-label\0"（10 字节），不是空串也不是 9 字节。
        // 之前用空 label 派生出的 exporter 完全不同，正是配对时双方 SPAKE2
        // key_material 不一致、设备端 `Failed to decrypt` 的根因。
        // use_context=false 时 BoringSSL 把 context 置空，两次 context 都是 Hash("")。
        derive_exporter(&self.exporter_master, len)
    }

    // ---- 记录层 ----

    fn send_plain(&mut self, typ: u8, payload: &[u8]) -> Result<()> {
        let mut rec = Vec::with_capacity(payload.len() + 5);
        rec.push(typ);
        rec.extend_from_slice(&[0x03, 0x03]);
        rec.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        rec.extend_from_slice(payload);
        self.tcp.write_all(&rec).context("TLS: 发送记录失败")
    }

    fn send_encrypted(&mut self, inner_type: u8, content: &[u8]) -> Result<()> {
        let mut plain = content.to_vec();
        plain.push(inner_type);
        let nonce = make_nonce(&self.client_iv, self.client_seq);
        let cipher = Aes128Gcm::new_from_slice(&self.client_key).expect("16 字节密钥");
        // TLS 1.3 的 AEAD **AAD 是 5 字节记录头**（RFC 8446 §5.2），
        // 传空 AAD 会导致对端 InvalidTag。
        let ct_len = plain.len() + 16;
        let aad = [23u8, 0x03, 0x03, (ct_len >> 8) as u8, ct_len as u8];
        let ct = cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: plain.as_slice(),
                    aad: &aad,
                },
            )
            .map_err(|_| crate::anyhow!("TLS: 记录加密失败"))?;
        self.client_seq += 1;

        let mut rec = Vec::with_capacity(ct.len() + 5);
        rec.push(23);
        rec.extend_from_slice(&[0x03, 0x03]);
        rec.extend_from_slice(&(ct.len() as u16).to_be_bytes());
        rec.extend_from_slice(&ct);
        self.tcp.write_all(&rec).context("TLS: 发送加密记录失败")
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
            .context("TLS: 读取记录头失败")?;
        let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
        let mut payload = vec![0u8; len];
        self.tcp
            .read_exact(&mut payload)
            .context("TLS: 读取记录体失败")?;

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
                let cipher = Aes128Gcm::new_from_slice(&self.server_key).expect("16 字节密钥");
                let aad = [hdr[0], hdr[1], hdr[2], hdr[3], hdr[4]];
                let mut pt = cipher
                    .decrypt(
                        &Nonce::from(nonce),
                        Payload {
                            msg: payload.as_slice(),
                            aad: &aad,
                        },
                    )
                    .map_err(|_| crate::anyhow!("TLS: 记录解密失败（密钥不一致）"))?;
                self.server_seq += 1;
                // inner = content || type [|| zeros]
                //
                // **不能**先删掉尾部所有零：BoringSSL 不发送 padding，而内容
                // 本身完全可能以 0x00 结尾（证书/签名的 DER 很常见）。删零会
                // 截断握手消息，使 transcript 与对端不一致——表现为 TLS 握手
                // 成功（Finished 校验的是 ServerHello 之前的 transcript），
                // 但之后的 exporter/应用密钥全错。
                let inner_type = pt.pop().ok_or_else(|| crate::anyhow!("TLS: 空明文记录"))?;
                Ok(Record {
                    inner_type,
                    content: pt,
                })
            }
            21 => {
                let level = payload.first().copied().unwrap_or(0);
                let desc = payload.get(1).copied().unwrap_or(0);
                crate::bail!("TLS: 对端 alert level={level} description={desc}")
            }
            other => crate::bail!("TLS: 未知记录类型 {other}"),
        }
    }

    /// 取下一条握手消息（自动跳过 ChangeCipherSpec）。
    fn next_handshake(&mut self) -> Result<(u8, Vec<u8>)> {
        loop {
            if self.pending.len() >= 4 {
                let len = u32::from_be_bytes([0, self.pending[1], self.pending[2], self.pending[3]])
                    as usize;
                if self.pending.len() >= 4 + len {
                    // 返回**完整**消息（含 4 字节头）：TLS 1.3 的 transcript
                    // 覆盖整个 handshake 消息，漏掉头会导致密钥派生错误。
                    let full = self.pending[..4 + len].to_vec();
                    self.pending.drain(..4 + len);
                    return Ok((full[0], full));
                }
            }
            let rec = self.read_record()?;
            match rec.inner_type {
                20 => continue,
                22 => self.pending.extend_from_slice(&rec.content),
                other => crate::bail!("TLS: 握手期间收到记录类型 {other}"),
            }
        }
    }

    // ---- 应用数据 ----

    /// 读满 `buf.len()` 字节（配对消息都是定长，语义与 `TlsConnection::ReadFully` 一致）。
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
                21 => crate::bail!("TLS: 对端发送 alert"),
                22 => continue,
                other => crate::bail!("TLS: 应用数据期间收到记录类型 {other}"),
            }
        }
        Ok(())
    }

    /// 发送应用数据。
    pub fn write_all(&mut self, data: &[u8]) -> Result<()> {
        self.send_encrypted(23, data)
    }

    pub fn shutdown(&mut self) {
        let _ = self.tcp.shutdown(std::net::Shutdown::Both);
    }
}

// ---- 编码辅助 ----

fn build_client_hello(random: &[u8; 32], session_id: &[u8; 32], pubkey: &[u8; 32]) -> Vec<u8> {
    let mut exts = Vec::new();

    // supported_versions: `ProtocolVersion versions<2..254>` —— 注意长度前缀是
    // **1 字节**（最大值 254），写成 2 字节会被 BoringSSL 判为 decode_error。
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
    // 跳过 legacy_version(2) + random(32)
    let mut pos = 34;
    let sid_len = *body
        .get(pos)
        .ok_or_else(|| crate::anyhow!("TLS: ServerHello 截断"))? as usize;
    pos += 1 + sid_len;
    // cipher_suite(2) + compression(1)
    let cipher = u16::from_be_bytes([
        *body
            .get(pos)
            .ok_or_else(|| crate::anyhow!("TLS: ServerHello 截断"))?,
        *body
            .get(pos + 1)
            .ok_or_else(|| crate::anyhow!("TLS: ServerHello 截断"))?,
    ]);
    if cipher != TLS_AES_128_GCM_SHA256 {
        crate::bail!("TLS: 服务端选择了不支持的 cipher {cipher:#06x}");
    }
    pos += 3;
    let ext_total = u16::from_be_bytes([
        *body
            .get(pos)
            .ok_or_else(|| crate::anyhow!("TLS: ServerHello 截断"))?,
        *body
            .get(pos + 1)
            .ok_or_else(|| crate::anyhow!("TLS: ServerHello 截断"))?,
    ]) as usize;
    pos += 2;
    let end = pos + ext_total;

    while pos + 4 <= end {
        let typ = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        let data = body
            .get(pos..pos + len)
            .ok_or_else(|| crate::anyhow!("TLS: 扩展越界"))?;
        pos += len;
        if typ == 0x0033 {
            // key_share: group(2) + len(2) + pubkey
            let group = u16::from_be_bytes([data[0], data[1]]);
            if group != GROUP_X25519 {
                crate::bail!("TLS: 服务端选了不支持的群 {group:#06x}");
            }
            let klen = u16::from_be_bytes([data[2], data[3]]) as usize;
            if klen != 32 {
                crate::bail!("TLS: x25519 公钥长度异常 {klen}");
            }
            let mut pk = [0u8; 32];
            pk.copy_from_slice(&data[4..36]);
            return Ok(MontgomeryPoint(pk));
        }
    }
    crate::bail!("TLS: ServerHello 缺少 key_share")
}

fn build_certificate(cert_der: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.push(0); // certificate_request_context 长度 = 0
    let entry_len = cert_der.len() + 5; // cert(3+len) + ext(2)
    body.extend_from_slice(&((entry_len) as u32).to_be_bytes()[1..]);
    body.extend_from_slice(&(cert_der.len() as u32).to_be_bytes()[1..]);
    body.extend_from_slice(cert_der);
    body.extend_from_slice(&0u16.to_be_bytes()); // 无扩展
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

fn key_of(secret: &[u8]) -> [u8; 16] {
    expand_label(secret, "key", &[], 16).try_into().unwrap()
}

fn iv_of(secret: &[u8]) -> [u8; 12] {
    expand_label(secret, "iv", &[], 12).try_into().unwrap()
}

/// TLS 1.3 的 nonce = iv XOR 左填充的 64 位序号。
fn make_nonce(iv: &[u8; 12], seq: u64) -> [u8; 12] {
    let mut n = *iv;
    let s = seq.to_be_bytes();
    for i in 0..8 {
        n[4 + i] ^= s[i];
    }
    n
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// TLS 1.3 exporter（BoringSSL `tls13_export_keying_material` 两层结构）。
/// 抽成纯函数以便用固定向量回归测试。
fn derive_exporter(exporter_master: &[u8; 32], len: usize) -> Vec<u8> {
    let empty_hash = Sha256::digest([]);
    // 第一层 label 是 "adb-label\0"（10 字节，含结尾 NUL），见 export_keying_material 注释。
    let derived = expand_label(exporter_master, "adb-label\0", &empty_hash, 32);
    expand_label(&derived, "exporter", &empty_hash, len)
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_xors_sequence_into_last_eight_bytes() {
        let iv = [0x11u8; 12];
        let n0 = make_nonce(&iv, 0);
        assert_eq!(n0, iv);
        let n1 = make_nonce(&iv, 1);
        assert_eq!(&n1[4..], &[0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x10]);
    }

    #[test]
    fn expand_label_matches_rfc8448_vectors_shape() {
        // 只校验长度与确定性；正确性由端到端握手证明。
        let secret = [7u8; 32];
        let a = expand_label(&secret, "key", &[], 16);
        let b = expand_label(&secret, "key", &[], 16);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert_ne!(a, expand_label(&secret, "iv", &[], 16));
    }

    #[test]
    fn key_schedule_matches_rfc8448() {
        // RFC 8448 "Simple 1-RTT Handshake" 的前三步，可精确校验 HKDF 实现。
        let early = hkdf_extract(&[], &[0u8; 32]);
        assert_eq!(
            hex(&early),
            "33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"
        );
        let empty_hash = Sha256::digest([]);
        let derived = expand_label(&early, "derived", &empty_hash, 32);
        assert_eq!(
            hex(&derived),
            "6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba"
        );
        let ecdhe = (0..32)
            .map(|i| {
                u8::from_str_radix(
                    &"8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d"
                        [i * 2..i * 2 + 2],
                    16,
                )
                .unwrap()
            })
            .collect::<Vec<u8>>();
        let hs = hkdf_extract(&derived, &ecdhe);
        assert_eq!(
            hex(&hs),
            "1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac"
        );
    }

    #[test]
    fn exporter_matches_boringssl_two_layer_vector() {
        // 用 BoringSSL `CRYPTO_tls13_hkdf_expand_label` 的逐字节逻辑（已对照
        // ssl/tls13_enc.cc + crypto/fipsmodule/tls/kdf.cc.inc）生成的固定向量。
        // 关键：第一层 label 必须是 "adb-label\0"（10 字节含 NUL），与 AOSP
        // SSL_export_keying_material(..., "adb-label", sizeof=10, ...) 一致。
        let es: [u8; 32] = (0..32u8).collect::<Vec<_>>().try_into().unwrap();
        let out = derive_exporter(&es, 64);
        assert_eq!(
            hex(&out),
            "a9eec854537abce7224ba7ac1e0edb2da159716433c843df09ae9c09bdb073e48\
             5ad61d89ec37f0e2a654b852b92aeeebb480345282e7ed5549d3146b04c5ebb"
        );
        // 空 label 会导出完全不同的值——这是之前配对失败的根因，防止回退。
        let empty_hash = Sha256::digest([]);
        let wrong = expand_label(
            &expand_label(&es, "", &empty_hash, 32),
            "exporter",
            &empty_hash,
            64,
        );
        assert_ne!(out, wrong);
    }

    #[test]
    fn client_hello_has_expected_shape() {
        let ch = build_client_hello(&[1u8; 32], &[2u8; 32], &[3u8; 32]);
        assert_eq!(ch[0], HS_CLIENT_HELLO);
        let body_len = u32::from_be_bytes([0, ch[1], ch[2], ch[3]]) as usize;
        assert_eq!(body_len + 4, ch.len());
        // legacy_version 必须是 0x0303
        assert_eq!(&ch[4..6], &[0x03, 0x03]);
    }
}
