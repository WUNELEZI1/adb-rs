//! Low-level ADB `sync:` protocol primitives (request/response framing).
//!
//! The sync protocol uses 8-byte headers: a 4-byte ID
//! (`SEND`/`RECV`/`DATA`/`DONE`/`OKAY`/`FAIL`/`STAT`/`LIST`/`DENT`/`QUIT`)
//! followed by a 4-byte **little-endian** length, then the payload.
//!
//! Per AOSP `adb/SYNC.TXT`: *"In fact all binary integers are Little-Endian in
//! the sync mode."* Lengths are written with `htoll()` / read with `ltohl()` on
//! the wire. The client never reads a response for chunk (`DATA`) requests — the
//! server replies with a single `OKAY` only after the final `DONE`.
//!
//! The functions are generic over any `AsyncRead + AsyncWrite` so they can be
//! unit-tested against an in-memory pipe rather than a real device socket.

use anyhow::{Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Write a sync header + payload.
pub(crate) async fn sync_write<S: AsyncWrite + Unpin>(
    stream: &mut S,
    id: &[u8; 4],
    data: &[u8],
) -> Result<()> {
    let len = u32::try_from(data.len())
        .map_err(|_| anyhow::anyhow!("sync payload exceeds u32 length: {}", data.len()))?;
    stream.write_all(id).await?;
    stream.write_all(&len.to_le_bytes()).await?;
    stream.write_all(data).await?;
    Ok(())
}

/// Read a sync header, returning the 4-byte ID and payload length.
pub(crate) async fn sync_read_header<S: AsyncRead + Unpin>(
    stream: &mut S,
) -> Result<([u8; 4], u32)> {
    let mut h = [0u8; 8];
    stream.read_exact(&mut h).await?;
    let mut id = [0u8; 4];
    id.copy_from_slice(&h[0..4]);
    let len = u32::from_le_bytes(h[4..8].try_into().unwrap());
    Ok((id, len))
}

/// Read exactly `n` bytes from the sync stream.
///
/// `n` comes from a device-supplied length field. A hostile or buggy device
/// could claim a huge length (e.g. `0xFFFFFFFF`) and cause a multi-GiB
/// allocation, so we refuse anything over [`SYNC_READ_MAX`].
pub(crate) async fn sync_read_exact<S: AsyncRead + Unpin>(
    stream: &mut S,
    n: usize,
) -> Result<Vec<u8>> {
    const SYNC_READ_MAX: usize = 16 * 1024 * 1024;
    if n > SYNC_READ_MAX {
        bail!(
            "sync: refusing to allocate {} bytes (max {})",
            n,
            SYNC_READ_MAX
        );
    }
    let mut buf = vec![0u8; n];
    if n > 0 {
        stream.read_exact(&mut buf).await?;
    }
    Ok(buf)
}

/// Stat result returned by [`sync_stat`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStat {
    /// File mode (same encoding as `st_mode`: permission bits + S_IFMT).
    pub mode: u32,
    /// File size in bytes.
    pub size: u64,
    /// Modification time, seconds since epoch.
    pub mtime: u64,
}

impl FileStat {
    /// Whether this entry is a directory (matches `S_ISDIR`, mode bit 0040000).
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    /// Whether this entry is a regular file (`S_ISREG`, mode bit 0100000).
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
}

/// A single directory entry returned by [`sync_list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub mode: u32,
    pub size: u64,
    pub mtime: u64,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
}

/// Stat a remote path. Returns mode/size/mtime.
pub async fn sync_stat<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    path: &str,
) -> Result<FileStat> {
    sync_write(stream, b"STAT", path.as_bytes()).await?;
    let (id, len) = sync_read_header(stream).await?;
    if &id != b"STAT" {
        bail!("sync_stat: expected STAT reply, got {id:?}");
    }
    let body = sync_read_exact(stream, len as usize).await?;
    parse_stat(&body)
}

/// List a remote directory. Returns one [`DirEntry`] per child (`.` and `..`
/// are filtered out by most devices, but we drop them defensively too).
pub async fn sync_list<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    path: &str,
) -> Result<Vec<DirEntry>> {
    sync_write(stream, b"LIST", path.as_bytes()).await?;
    let mut out = Vec::new();
    loop {
        let (id, len) = sync_read_header(stream).await?;
        match &id {
            b"DONE" => break,
            b"DENT" => {
                let body = sync_read_exact(stream, len as usize).await?;
                let entry = parse_dent(&body)?;
                if entry.name != "." && entry.name != ".." {
                    out.push(entry);
                }
            }
            other => bail!("sync_list: unexpected id {other:?}"),
        }
    }
    Ok(out)
}

/// Send `QUIT` to gracefully close the `sync:` session.
pub async fn sync_quit<S: AsyncWrite + Unpin>(stream: &mut S) -> Result<()> {
    sync_write(stream, b"QUIT", &[]).await
}

/// Parse the 12-byte `STAT` payload: mode (LE), size (LE), mtime (LE).
pub(crate) fn parse_stat(body: &[u8]) -> Result<FileStat> {
    if body.len() < 12 {
        bail!("sync STAT payload too short ({} bytes)", body.len());
    }
    let u32le = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    Ok(FileStat {
        mode: u32le(0),
        size: u32le(4) as u64,
        mtime: u32le(8) as u64,
    })
}

/// Parse a `DENT` payload: mode, size, mtime, namelen (all LE u32) followed by
/// the name bytes.
pub(crate) fn parse_dent(body: &[u8]) -> Result<DirEntry> {
    if body.len() < 16 {
        bail!("sync DENT payload too short ({} bytes)", body.len());
    }
    let u32le = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let mode = u32le(0);
    let size = u32le(4) as u64;
    let mtime = u32le(8) as u64;
    let name_len = u32le(12) as usize;
    let end = 16usize
        .checked_add(name_len)
        .ok_or_else(|| anyhow::anyhow!("sync DENT name length overflow"))?;
    if end > body.len() {
        bail!(
            "sync DENT name is truncated (declared {name_len} bytes, have {})",
            body.len() - 16
        );
    }
    let name = String::from_utf8_lossy(&body[16..end]).into_owned();
    Ok(DirEntry {
        name,
        mode,
        size,
        mtime,
    })
}

/// Build a `sync:` SEND argument for a file or directory: `<remote>,<mode>`.
///
/// The separator is a comma and the mode is the full `st_mode` value in
/// DECIMAL — AOSP's `do_send` splits on the *last* comma and parses the tail
/// with `strtoul(..., 0)`; the adb client sends e.g. `33188` for a regular
/// file (`0o100644`) and `16877` for a directory (`0o40755`). A NUL separator
/// or a `0o`-prefixed mode would be rejected (`missing , in ID_SEND`).
pub(crate) fn send_arg(remote: &str, mode: u32) -> String {
    format!("{remote},{mode}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_payload_parses_mode_size_mtime() {
        let mut b = Vec::new();
        b.extend_from_slice(&0o100644u32.to_le_bytes()); // regular file
        b.extend_from_slice(&1234u32.to_le_bytes());
        b.extend_from_slice(&1_700_000_000u32.to_le_bytes());
        let s = parse_stat(&b).unwrap();
        assert_eq!(s.mode, 0o100644);
        assert_eq!(s.size, 1234);
        assert_eq!(s.mtime, 1_700_000_000);
        assert!(s.is_file());
        assert!(!s.is_dir());
    }

    #[test]
    fn dent_payload_parses_name_and_dir_flag() {
        let mode = 0o040755u32; // directory
        let name = b"subdir";
        let mut b = Vec::new();
        b.extend_from_slice(&mode.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        b.extend_from_slice(&(name.len() as u32).to_le_bytes());
        b.extend_from_slice(name);
        let e = parse_dent(&b).unwrap();
        assert_eq!(e.name, "subdir");
        assert_eq!(e.mode, mode);
        assert!(e.is_dir());
    }

    #[test]
    fn dent_short_or_truncated_payload_is_rejected() {
        assert!(parse_dent(&[0u8; 8]).is_err());
        let mut b = vec![0u8; 16];
        b[12..16].copy_from_slice(&10u32.to_le_bytes());
        b.extend_from_slice(b"short");
        assert!(parse_dent(&b).is_err());
    }

    #[tokio::test]
    async fn stat_roundtrip_over_pipe() {
        // Build a fake device response on an in-memory pipe and ensure
        // sync_stat parses it.
        let (mut client, mut dev) = tokio::io::duplex(1024);
        let dev_task = tokio::spawn(async move {
            // Read the STAT request (id + len + path) and echo a STAT reply.
            // The wire length is little-endian (AOSP SYNC.TXT).
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).await.unwrap();
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).await.unwrap();
            assert_eq!(&path, b"/data/local/tmp");
            // Reply: id STAT, len 12, body(mode,size,mtime).
            let mut reply = vec![0u8; 8 + 12];
            reply[0..4].copy_from_slice(b"STAT");
            reply[4..8].copy_from_slice(&12u32.to_le_bytes());
            reply[8..12].copy_from_slice(&0o100644u32.to_le_bytes());
            reply[12..16].copy_from_slice(&42u32.to_le_bytes());
            reply[16..20].copy_from_slice(&9u32.to_le_bytes());
            dev.write_all(&reply).await.unwrap();
        });
        let st = sync_stat(&mut client, "/data/local/tmp").await.unwrap();
        assert_eq!(st.mode, 0o100644);
        assert_eq!(st.size, 42);
        assert_eq!(st.mtime, 9);
        dev_task.await.unwrap();
    }
}
