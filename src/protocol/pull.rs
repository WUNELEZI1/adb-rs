//! `pull:` file transfer (RECV over the `sync:` service).

use std::path::Path;

use crate::error::Result;
use std::fs::File;
use std::io::{Read, Write};

use crate::protocol::push::SYNC_DATA_MAX;
use crate::protocol::sync::{sync_read_exact, sync_read_header, sync_write};

/// Pull `remote` from the device into a local file, reporting progress in bytes.
pub fn pull_file<S: Read + Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    sync_write(stream, b"RECV", remote.as_bytes())?;
    let mut file = File::create(local)?;
    loop {
        let (id, len) = sync_read_header(stream)?;
        match &id {
            b"DATA" => {
                let mut remaining = len as usize;
                while remaining > 0 {
                    let chunk = remaining.min(SYNC_DATA_MAX);
                    let data = sync_read_exact(stream, chunk)?;
                    file.write_all(&data)?;
                    remaining -= chunk;
                    on_progress(chunk as u64);
                }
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
