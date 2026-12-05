//! `pull:` file transfer (RECV over the `sync:` service).

use std::path::Path;

use crate::error::Result;
use std::fs::File;
use std::io::{Read, Write};

use crate::protocol::push::SYNC_DATA_MAX;
use crate::protocol::sync::{sync_read_exact, sync_read_header, sync_write};

/// `sendrecv_v2` 拉取：`RCV2 <path>` + `RCV2 <flags>`，随后与 v1 相同的
/// DATA/DONE 流（设备侧块大小仍是 64 KiB）。
pub fn pull_file_v2<S: Read + Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    sync_write(stream, b"RCV2", remote.as_bytes())?;
    // `sync_recv_v2 {id, flags}`：裸 8 字节，无长度字段。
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

/// 把 sync 的 DATA/DONE 流写入本地文件（v1/v2 共用）。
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
