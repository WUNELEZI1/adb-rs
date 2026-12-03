//! `adb-rs jdwp` — list debuggable Java process ids via the `jdwp` device
//! service.
//!
//! adbd streams the pids of debuggable processes (one per line, continuously
//! updated). We print whatever arrives until the link closes.

use crate::error::Result;
use tokio::io::AsyncReadExt;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service("jdwp").await?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => print!("{}", String::from_utf8_lossy(&buf[..n])),
        }
    }
    Ok(())
}
