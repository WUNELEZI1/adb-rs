//! `adb-rs screencap [file]` — capture the device screen via
//! `exec:screencap -p` and write the raw PNG bytes to a local file (default
//! `screencap-<unix-ts>.png`).

use anyhow::{Context, Result};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    out: Option<&str>,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service("exec:screencap -p").await?;
    let mut stream = client.into_stream();

    let path = match out {
        Some(p) => p.to_string(),
        None => format!(
            "screencap-{}.png",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
    };
    let mut file = File::create(&path).await.context("create output file")?;
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                file.write_all(&buf[..n]).await?;
                total += n as u64;
            }
        }
    }
    file.flush().await?;
    println!("saved {total} bytes to {path}");
    Ok(())
}
