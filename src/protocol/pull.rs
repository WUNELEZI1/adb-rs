//! `pull:` file transfer (RECV over the `sync:` service).

use std::path::Path;

use crate::error::Result;
use std::fs::File;
use std::io::{Read, Write};

use crate::protocol::push::SYNC_DATA_MAX;
use crate::protocol::sync::{sync_read_exact, sync_read_header, sync_write};

/// `sendrecv_v2` pull: `RCV2 <path>` + `RCV2 <flags>`, then the same DATA/DONE
/// stream as v1 (the device-side chunk size stays 64 KiB).
pub fn pull_file_v2<S: Read + Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    sync_write(stream, b"RCV2", remote.as_bytes())?;
    // `sync_recv_v2 {id, flags}`: a bare 8 bytes with no length field.
    let mut head = Vec::with_capacity(8);
    head.extend_from_slice(b"RCV2");
    head.extend_from_slice(&0u32.to_le_bytes());
    stream.write_all(&head)?;
    recv_into_file(stream, local, on_progress)
}

/// Pull `remote` from the device into a local file, reporting progress in bytes.
pub fn pull_file<S: Read + Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    sync_write(stream, b"RECV", remote.as_bytes())?;
    recv_into_file(stream, local, on_progress)
}

/// Write the sync DATA/DONE stream into a local file (shared by v1/v2).
fn recv_into_file<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let mut file = File::create(local)?;
    loop {
        let (id, len) = sync_read_header(stream)?;
        match &id {
            b"DATA" => {
                // Read the whole DATA payload and write it to disk once: the device-side chunk is 64 KiB,
                // so per-chunk writes would cause thousands of syscalls; batching cuts that sharply
                // (byte-stream content is unaffected).
                let mut remaining = len as usize;
                let mut buf = Vec::with_capacity(remaining.min(SYNC_DATA_MAX * 16));
                while remaining > 0 {
                    let chunk = remaining.min(SYNC_DATA_MAX);
                    buf.extend_from_slice(&sync_read_exact(stream, chunk)?);
                    remaining -= chunk;
                }
                file.write_all(&buf)?;
                on_progress(buf.len() as u64);
            }
            b"DONE" => break,
            b"FAIL" => {
                let msg = sync_read_exact(stream, len as usize)?;
                crate::bail!("adb pull failed: {}", String::from_utf8_lossy(&msg));
            }
            _ => crate::bail!("unexpected sync id"),
        }
    }
    Ok(())
}
