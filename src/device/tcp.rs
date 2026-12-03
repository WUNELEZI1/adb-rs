//! TCP device transport: bridges a `tokio::net::TcpStream` into the multiplexer.

use crate::error::{Context, Result};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::auth::AuthKey;
use crate::transport::{ADB_MAX_DATA_TCP, DeviceConnection, spawn_connection};

/// Connect to a remote `adbd` over TCP and return a multiplexed connection.
pub async fn connect_tcp(addr: SocketAddr, auth: Arc<AuthKey>) -> Result<DeviceConnection> {
    let stream = TcpStream::connect(addr)
        .await
        .context("connect to TCP device")?;
    stream.set_nodelay(true).ok();

    let (mut read_half, mut write_half) = stream.into_split();
    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, mut to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    tokio::spawn(async move {
        let mut buf = [0u8; 65536];
        loop {
            match read_half.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if dev_tx.send(buf[..n].to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    tokio::spawn(async move {
        while let Some(bytes) = to_dev_rx.recv().await {
            if write_half.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });

    spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_TCP, auth).await
}
