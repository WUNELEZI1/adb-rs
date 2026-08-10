//! Low-level ADB `sync:` protocol primitives (request/response framing).
//!
//! The sync protocol uses 8-byte headers: a 4-byte big-endian ID
//! (`SEND`/`RECV`/`DATA`/`DONE`/`OKAY`/`FAIL`) followed by a 4-byte
//! big-endian length, then the payload.

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Write a sync header + payload.
pub(crate) async fn sync_write(stream: &mut TcpStream, id: &[u8; 4], data: &[u8]) -> Result<()> {
    stream.write_all(id).await?;
    stream.write_all(&(data.len() as u32).to_be_bytes()).await?;
    stream.write_all(data).await?;
    Ok(())
}

/// Read a sync header, returning the 4-byte ID and payload length.
pub(crate) async fn sync_read_header(stream: &mut TcpStream) -> Result<([u8; 4], u32)> {
    let mut h = [0u8; 8];
    stream.read_exact(&mut h).await?;
    let mut id = [0u8; 4];
    id.copy_from_slice(&h[0..4]);
    let len = u32::from_be_bytes(h[4..8].try_into().unwrap());
    Ok((id, len))
}

/// Read exactly `n` bytes from the sync stream.
pub(crate) async fn sync_read_exact(stream: &mut TcpStream, n: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; n];
    if n > 0 {
        stream.read_exact(&mut buf).await?;
    }
    Ok(buf)
}
