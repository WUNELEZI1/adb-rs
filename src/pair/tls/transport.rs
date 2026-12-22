//! TLS application-data record layer for ongoing ADB traffic over `A_STLS`.

use std::io::{self, Read, Write};
use std::net::TcpStream;

use super::keys::make_nonce;
use crate::crypto::aes_gcm::Aes128Gcm;

const RECORD_APP_DATA: u8 = 23;
const RECORD_ALERT: u8 = 21;
const MAX_TLS_RECORD: usize = 16 * 1024;

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

pub struct TlsReadHalf {
    pub(super) tcp: TcpStream,
    pub(super) key: [u8; 16],
    pub(super) iv: [u8; 12],
    pub(super) seq: u64,
    pub(super) pending: Vec<u8>,
}

impl Read for TlsReadHalf {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if !self.pending.is_empty() {
                let n = buf.len().min(self.pending.len());
                buf[..n].copy_from_slice(&self.pending[..n]);
                self.pending.drain(..n);
                return Ok(n);
            }
            let mut hdr = [0u8; 5];
            self.tcp.read_exact(&mut hdr)?;
            let len = u16::from_be_bytes([hdr[3], hdr[4]]) as usize;
            if len > MAX_TLS_RECORD + 256 {
                return Err(invalid("TLS record too large"));
            }
            let mut payload = vec![0u8; len];
            self.tcp.read_exact(&mut payload)?;
            match hdr[0] {
                RECORD_APP_DATA => {
                    let nonce = make_nonce(&self.iv, self.seq);
                    let cipher = Aes128Gcm::new(&self.key);
                    let mut pt = cipher
                        .decrypt(&nonce, &hdr, &payload)
                        .ok_or_else(|| invalid("TLS record decryption failed"))?;
                    self.seq += 1;
                    let inner = pt
                        .pop()
                        .ok_or_else(|| invalid("empty TLS plaintext record"))?;
                    match inner {
                        RECORD_APP_DATA => {
                            self.pending = pt;
                        }
                        22 => continue, // post-handshake message (NewSessionTicket / KeyUpdate ignored)
                        RECORD_ALERT => return Ok(0),
                        other => return Err(invalid(format!("unexpected TLS inner type {other}"))),
                    }
                }
                20 | 22 => continue, // compatibility CCS / plain handshake noise
                RECORD_ALERT => return Ok(0),
                other => return Err(invalid(format!("unknown TLS record type {other}"))),
            }
        }
    }
}

pub struct TlsWriteHalf {
    pub(super) tcp: TcpStream,
    pub(super) key: [u8; 16],
    pub(super) iv: [u8; 12],
    pub(super) seq: u64,
}

impl Write for TlsWriteHalf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        for chunk in buf.chunks(MAX_TLS_RECORD) {
            let mut plain = Vec::with_capacity(chunk.len() + 1);
            plain.extend_from_slice(chunk);
            plain.push(RECORD_APP_DATA);
            let ct_len = plain.len() + 16;
            if ct_len > u16::MAX as usize {
                return Err(invalid("TLS record exceeds 16-bit length"));
            }
            let aad = [
                RECORD_APP_DATA,
                0x03,
                0x03,
                (ct_len >> 8) as u8,
                ct_len as u8,
            ];
            let nonce = make_nonce(&self.iv, self.seq);
            let cipher = Aes128Gcm::new(&self.key);
            let ct = cipher.encrypt(&nonce, &aad, &plain);
            self.seq += 1;
            let mut rec = Vec::with_capacity(ct.len() + 5);
            rec.extend_from_slice(&aad);
            rec.extend_from_slice(&ct);
            self.tcp.write_all(&rec)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}
