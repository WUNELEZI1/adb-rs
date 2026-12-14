//! TCP device transport: bridges a `tokio::net::TcpStream` into the multiplexer.

use crate::error::{Context, Result};
use crate::runtime::mpsc;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::net::TcpStream;
use std::sync::Arc;

use crate::auth::AuthKey;
use crate::transport::{ADB_MAX_DATA_TCP, DeviceConnection, spawn_connection};

/// Connect to a remote `adbd` over TCP and return a multiplexed connection.
pub fn connect_tcp(addr: SocketAddr, auth: Arc<AuthKey>) -> Result<DeviceConnection> {
    let stream = TcpStream::connect(addr).context("connect to TCP device")?;
    stream.set_nodelay(true).ok();

    let mut write_half = stream.try_clone()?;
    let mut read_half = stream;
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

    spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_TCP, auth)
}
