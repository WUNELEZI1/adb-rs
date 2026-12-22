//! TCP device transport: sends the initial CNXN, handles the Android 11+
//! `A_STLS` TLS 1.3 upgrade for wireless debugging, and bridges the resulting
//! byte stream into the multiplexer actor.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::auth::AuthKey;
use crate::error::{Context, Result};
use crate::pair::tls::{TlsClient, TlsReadHalf, TlsWriteHalf};
use crate::runtime::mpsc;
use crate::transport::{
    A_CNXN, A_STLS, A_STLS_VERSION, ADB_MAX_DATA_TCP, ADB_VERSION, AdbMessage, DeviceConnection,
    spawn_connection_after_cnxn,
};

const CONNECT_REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TOTAL_TIMEOUT: Duration = Duration::from_secs(60);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Connect to a remote `adbd` over TCP and return a multiplexed connection.
///
/// The initial CNXN is sent here (before the actor starts) because a TLS-enabled
/// wireless-debugging port answers it with `A_STLS`: we must reply `A_STLS`,
/// perform the TLS 1.3 client handshake with a certificate holding our ADB key,
/// and only then let the actor read the device's CNXN over the encrypted stream.
pub fn connect_tcp(addr: SocketAddr, auth: Arc<AuthKey>) -> Result<DeviceConnection> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .context("connect to TCP device")?;
    stream.set_nodelay(true).ok();

    let banner = format!("host::features={}\0", crate::protocol::host::features()).into_bytes();
    let cnxn = AdbMessage::new(A_CNXN, ADB_VERSION, ADB_MAX_DATA_TCP, banner).encode();
    stream.write_all(&cnxn).context("send initial CNXN")?;
    stream.flush().ok();

    let start = Instant::now();
    let first = loop {
        stream.set_read_timeout(Some(CONNECT_REPLY_TIMEOUT)).ok();
        match read_adb_packet(&mut stream) {
            Ok(pkt) => break pkt,
            Err(e) if is_timeout(&e) => {
                if start.elapsed() > CONNECT_TOTAL_TIMEOUT {
                    crate::bail!(
                        "TCP device handshake timed out (no reply to CNXN within 60s — \
                         is the device listening for ADB on this port?)"
                    );
                }
                debug!("tcp connect: no reply to CNXN within 5s; resending");
                stream.write_all(&cnxn).context("resend CNXN")?;
                stream.flush().ok();
            }
            Err(e) => return Err(e).context("read initial ADB packet from TCP device"),
        }
    };

    let cmd = u32::from_le_bytes(first[..4].try_into().unwrap());
    if cmd == A_STLS {
        stream.set_read_timeout(Some(TLS_HANDSHAKE_TIMEOUT)).ok();
        // Acknowledge the TLS request before starting the handshake (AOSP send_tls_request).
        let reply = AdbMessage::new(A_STLS, A_STLS_VERSION, 0, Vec::new()).encode();
        stream.write_all(&reply).context("send STLS reply")?;
        stream.flush().ok();

        // adbd checks the client certificate's public key against its trusted
        // adb_keys list, so the certificate must wrap our real ADB key (not a
        // throwaway key like the pairing handshake).
        let cert = crate::pair::x509::self_signed_with_key("adb-rs", &auth.private)?;
        let tls = TlsClient::connect_stream(stream, &cert, &auth.private)
            .context("TLS handshake for A_STLS failed")?;
        tls.set_read_timeout(None);
        let (read_half, write_half) = tls.into_halves()?;
        debug!("STLS TLS handshake complete");
        return spawn_tls_connection(read_half, write_half, auth);
    }

    stream.set_read_timeout(None).ok();
    spawn_raw_connection(stream, first, auth)
}

/// Read one raw ADB frame (24-byte header + payload) for STLS detection.
fn read_adb_packet(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 24];
    stream.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header[12..16].try_into().unwrap()) as usize;
    if len > 16 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("initial ADB packet too large: {len}"),
        ));
    }
    let mut out = Vec::with_capacity(24 + len);
    out.extend_from_slice(&header);
    if len > 0 {
        let mut body = vec![0u8; len];
        stream.read_exact(&mut body)?;
        out.extend_from_slice(&body);
    }
    Ok(out)
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn spawn_raw_connection(
    mut read_half: TcpStream,
    prelude: Vec<u8>,
    auth: Arc<AuthKey>,
) -> Result<DeviceConnection> {
    let mut write_half = read_half.try_clone().context("clone TCP socket")?;
    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    // Feed the already-consumed first reply before any bytes read by the pump.
    dev_tx
        .send(prelude)
        .map_err(|_| crate::anyhow!("transport reader closed"))?;

    std::thread::spawn(move || {
        let mut buf = [0u8; 65536];
        loop {
            match read_half.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if dev_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    std::thread::spawn(move || {
        while let Some(bytes) = to_dev_rx.recv() {
            if write_half.write_all(&bytes).is_err() {
                break;
            }
        }
    });

    spawn_connection_after_cnxn(dev_rx, to_dev_tx, ADB_MAX_DATA_TCP, auth)
}

fn spawn_tls_connection(
    mut read_half: TlsReadHalf,
    mut write_half: TlsWriteHalf,
    auth: Arc<AuthKey>,
) -> Result<DeviceConnection> {
    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    std::thread::spawn(move || {
        let mut buf = [0u8; 65536];
        loop {
            match read_half.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if dev_tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    std::thread::spawn(move || {
        while let Some(bytes) = to_dev_rx.recv() {
            if write_half.write_all(&bytes).is_err() {
                break;
            }
        }
    });

    spawn_connection_after_cnxn(dev_rx, to_dev_tx, ADB_MAX_DATA_TCP, auth)
}
