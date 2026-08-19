//! `adb-rs tcpip <port>` — restart adbd listening on TCP.
//!
//! Opens the `tcpip:<port>` device service and prints adbd's reply (e.g.
//! `restarting in TCP mode port: 5555`).

use anyhow::Result;
use std::io::Write;
use tokio::io::AsyncReadExt;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(client: &mut AdbClient, serial: Option<&str>, port: u16) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service(&format!("tcpip:{port}")).await?;
    let mut stream = client.into_stream();
    let mut buf = [0u8; 4096];
    let n = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read(&mut buf),
    )
    .await
    .unwrap_or(Ok(0))
    .unwrap_or(0);
    print!("{}", String::from_utf8_lossy(&buf[..n]));
    let _ = std::io::stdout().flush();
    Ok(())
}
