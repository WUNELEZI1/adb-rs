//! `push:` file transfer (SEND/DATA/DONE over the `sync:` service).

use std::path::Path;

use crate::error::{Context, Result};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::protocol::sync::{send_arg, sync_read_exact, sync_read_header, sync_write};

/// Maximum chunk size for a single `DATA` packet (64 KiB).
pub const SYNC_DATA_MAX: usize = 65536;

/// Send the terminating `DONE` sync message: an 8-byte header whose *length*
/// field carries the mtime (**little-endian**), with **no payload** — exactly
/// what AOSP's `sync_send` does (`msg.data.id = ID_DONE; msg.data.size =
/// htoll(mtime)`). A `sync_write(b"DONE", ...)` would be wrong here: it would
/// put the length in the header and emit an 8-byte payload the device never
/// reads, which desynchronises the next frame.
async fn send_done<S: AsyncWrite + Unpin>(stream: &mut S, mtime: u32) -> Result<()> {
    stream.write_all(b"DONE").await?;
    stream.write_all(&mtime.to_le_bytes()).await?;
    Ok(())
}

/// Read the single terminal response after DONE. Only `OKAY` with a zero
/// length is success; treating DONE/DATA/unknown ids as success hides errors.
async fn read_terminal_status<S: AsyncRead + Unpin>(stream: &mut S) -> Result<()> {
    let (id, len) = sync_read_header(stream).await?;
    match &id {
        b"OKAY" if len == 0 => Ok(()),
        b"OKAY" => crate::bail!("adb push: OKAY response has nonzero length {len}"),
        b"FAIL" => {
            let msg = sync_read_exact(stream, len as usize).await?;
            crate::bail!("adb push failed: {}", String::from_utf8_lossy(&msg));
        }
        other => crate::bail!("adb push: unexpected terminal response {other:?}"),
    }
}

/// Push a local file to `remote` on the device, reporting progress in bytes.
pub async fn push_file<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let meta = tokio::fs::metadata(local)
        .await
        .context("stat local file")?;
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
        // Per AOSP `SYNC.TXT` the server does NOT acknowledge individual DATA
        // chunks — it replies with a single OKAY (or FAIL) only after DONE.
        // Reading here would deadlock against a real adbd. We therefore only
        // check the terminal response below.
        on_progress(n as u64);
    }
    send_done(stream, mtime as u32).await?;

    read_terminal_status(stream).await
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
    send_done(stream, 0).await?;
    read_terminal_status(stream).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The push wire format must match AOSP exactly: SEND arg `<remote>,<mode>`
    /// (decimal st_mode, comma separator), DATA chunks, then a DONE whose
    /// length field is the mtime and which has NO payload.
    #[tokio::test]
    async fn push_file_wire_format_matches_aosp() {
        let dir = std::env::temp_dir().join("adb-rs-push-test");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("hello.txt");
        std::fs::write(&local, b"hello world").unwrap();

        let (mut client, mut dev) = tokio::io::duplex(1024);
        let dev_task = tokio::spawn(async move {
            let mut h = [0u8; 8];
            // SEND
            dev.read_exact(&mut h).await.unwrap();
            assert_eq!(&h[0..4], b"SEND");
            // Wire length is little-endian.
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut arg = vec![0u8; len];
            dev.read_exact(&mut arg).await.unwrap();
            let arg = String::from_utf8(arg).unwrap();
            // AOSP do_send semantics: split at the LAST comma, strtoul.
            let comma = arg.rfind(',').expect("missing , in ID_SEND");
            assert_eq!(&arg[..comma], "/data/local/tmp/hello.txt");
            let mode: u32 = arg[comma + 1..].parse().unwrap();
            assert_eq!(mode, 0o100644);
            // DATA chunk
            dev.read_exact(&mut h).await.unwrap();
            assert_eq!(&h[0..4], b"DATA");
            let dlen = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut data = vec![0u8; dlen];
            dev.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"hello world");
            // AOSP: no OKAY after DATA. The device only replies after DONE.
            // DONE: header-only, length field = mtime
            dev.read_exact(&mut h).await.unwrap();
            assert_eq!(&h[0..4], b"DONE");
            let mtime = u32::from_le_bytes(h[4..8].try_into().unwrap());
            assert!(mtime > 0);
            dev.write_all(b"OKAY\0\0\0\0").await.unwrap();
        });

        let mut total = 0u64;
        push_file(&mut client, &local, "/data/local/tmp/hello.txt", |n| {
            total += n
        })
        .await
        .unwrap();
        assert_eq!(total, 11);
        dev_task.await.unwrap();
        let _ = std::fs::remove_file(&local);
    }

    #[tokio::test]
    async fn terminal_status_rejects_non_okay_response() {
        let (mut client, mut dev) = tokio::io::duplex(64);
        let dev_task = tokio::spawn(async move {
            dev.write_all(b"DONE\0\0\0\0").await.unwrap();
        });
        assert!(read_terminal_status(&mut client).await.is_err());
        dev_task.await.unwrap();
    }

    #[tokio::test]
    async fn push_dir_wire_format_matches_aosp() {
        let (mut client, mut dev) = tokio::io::duplex(1024);
        let dev_task = tokio::spawn(async move {
            let mut h = [0u8; 8];
            // SEND "<dir>/",16877
            dev.read_exact(&mut h).await.unwrap();
            assert_eq!(&h[0..4], b"SEND");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut arg = vec![0u8; len];
            dev.read_exact(&mut arg).await.unwrap();
            let arg = String::from_utf8(arg).unwrap();
            let comma = arg.rfind(',').unwrap();
            assert_eq!(&arg[..comma], "/data/local/tmp/newdir/");
            assert_eq!(arg[comma + 1..].parse::<u32>().unwrap(), 0o40755);
            // DONE (length 0)
            dev.read_exact(&mut h).await.unwrap();
            assert_eq!(&h[0..4], b"DONE");
            assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 0);
            dev.write_all(b"OKAY\0\0\0\0").await.unwrap();
        });
        push_dir(&mut client, "/data/local/tmp/newdir")
            .await
            .unwrap();
        dev_task.await.unwrap();
    }
}
