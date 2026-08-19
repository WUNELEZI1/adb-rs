//! `push:` file transfer (SEND/DATA/DONE over the `sync:` service).

use std::path::Path;

use anyhow::{Context, Result};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use crate::protocol::sync::{send_arg, sync_read_exact, sync_read_header, sync_write};

/// Maximum chunk size for a single `DATA` packet (64 KiB).
pub const SYNC_DATA_MAX: usize = 65536;

/// Push a local file to `remote` on the device, reporting progress in bytes.
pub async fn push_file<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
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
    // SEND argument: "<remote>,<mode>" — full st_mode in decimal. A regular
    // file is S_IFREG|0644 = 0o100644 = 33188 (AOSP `do_send` splits on the
    // comma and applies `mode &= 0777` itself).
    let arg = send_arg(remote, 0o100644);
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

/// Create a remote directory by sending a `SEND` whose path ends with `/`.
/// `adbd` interprets the S_IFDIR mode (0o40755 = 16877) as "make a directory"
/// and `mkdir -p`s the path.
pub async fn push_dir<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    remote: &str,
) -> Result<()> {
    let dir = remote.trim_end_matches('/').to_string() + "/";
    let arg = send_arg(&dir, 0o40755);
    sync_write(stream, b"SEND", arg.as_bytes()).await?;
    sync_write(stream, b"DONE", &[0u8; 4]).await?;
    let (id, len) = sync_read_header(stream).await?;
    if &id == b"FAIL" {
        let msg = sync_read_exact(stream, len as usize).await?;
        anyhow::bail!("adb push (mkdir) failed: {}", String::from_utf8_lossy(&msg));
    }
    Ok(())
}
