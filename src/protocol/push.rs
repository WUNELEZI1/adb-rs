//! `push:` file transfer (SEND/DATA/DONE over the `sync:` service).

use std::path::Path;

use anyhow::{Context, Result};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

use crate::protocol::sync::{sync_read_exact, sync_read_header, sync_write};

/// Maximum chunk size for a single `DATA` packet (64 KiB).
pub const SYNC_DATA_MAX: usize = 65536;

/// Push a local file to `remote` on the device, reporting progress in bytes.
pub async fn push_file(
    stream: &mut TcpStream,
    local: &Path,
    remote: &str,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let meta = tokio::fs::metadata(local).await.context("stat local file")?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // SEND argument format: "<remote-path>\0<mode in decimal>".
    let arg = format!("{remote}\0{:#o}", 0o644);
    sync_write(stream, b"SEND", arg.as_bytes()).await?;

    let mut file = File::open(local).await?;
    let mut buf = vec![0u8; SYNC_DATA_MAX];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        sync_write(stream, b"DATA", &buf[..n]).await?;
        // The device acknowledges each DATA chunk with OKAY (or FAIL on error).
        let (id, len) = sync_read_header(stream).await?;
        if &id == b"FAIL" {
            let msg = sync_read_exact(stream, len as usize).await?;
            anyhow::bail!("adb push failed: {}", String::from_utf8_lossy(&msg));
        }
        on_progress(n as u64);
    }
    sync_write(stream, b"DONE", &mtime.to_be_bytes()).await?;

    // Final status from the device.
    let (id, len) = sync_read_header(stream).await?;
    if &id == b"FAIL" {
        let msg = sync_read_exact(stream, len as usize).await?;
        anyhow::bail!("adb push failed: {}", String::from_utf8_lossy(&msg));
    }
    Ok(())
}
