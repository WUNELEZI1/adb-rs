//! ADB *local* protocol codec (the `host:` protocol spoken between the client
//! and the server on 127.0.0.1:5037).
//!
//! Every message is framed as a 4-digit lowercase-hex length (matching AOSP's
//! `snprintf("%04x", len)`) followed by the payload bytes. Status replies are
//! the literal 4 bytes `OKAY` / `FAIL`, optionally followed by a
//! length-prefixed payload.

use std::io;
use std::str::from_utf8;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Encode a length-prefixed local-protocol message.
pub fn encode_local(payload: &[u8]) -> Vec<u8> {
    let mut v = format!("{:04x}", payload.len()).into_bytes();
    v.extend_from_slice(payload);
    v
}

/// Read one length-prefixed local-protocol message.
pub async fn read_local_message(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let text = from_utf8(&len_buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad length prefix"))?;
    let len = usize::from_str_radix(text, 16)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad length prefix"))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload).await?;
    Ok(payload)
}

/// Write `OKAY` followed by a length-prefixed payload.
pub async fn write_okay_data(stream: &mut TcpStream, data: &[u8]) -> io::Result<()> {
    stream.write_all(b"OKAY").await?;
    stream.write_all(&encode_local(data)).await?;
    stream.flush().await
}

/// Build a `FAIL` status frame with a length-prefixed error payload.
pub fn encode_fail(msg: &str) -> Vec<u8> {
    let mut v = b"FAIL".to_vec();
    v.extend_from_slice(&encode_local(msg.as_bytes()));
    v
}
