//! `pull:` file transfer (RECV over the `sync:` service).

use std::path::Path;

use crate::error::Result;
use std::fs::File;
use std::io::{Read, Write};

use crate::protocol::push::{SYNC_DATA_MAX, SYNC_FLAG_LZ4};
use crate::protocol::sync::{sync_read_exact, sync_read_header, sync_write};
use fs_toolkit::compress::lz4_stream::FrameDecoder;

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

/// `sendrecv_v2` pull with LZ4 compression (`-z lz4`).
pub fn pull_file_v2_lz4<S: Read + Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    sync_write(stream, b"RCV2", remote.as_bytes())?;
    let mut head = Vec::with_capacity(8);
    head.extend_from_slice(b"RCV2");
    head.extend_from_slice(&SYNC_FLAG_LZ4.to_le_bytes());
    stream.write_all(&head)?;
    recv_into_file_compressed(stream, local, on_progress)
}

/// Decode an LZ4-framed DATA/DONE stream into a local file.
fn recv_into_file_compressed<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let mut file = File::create(local)?;
    let mut dec = FrameDecoder::new();
    loop {
        let (id, len) = sync_read_header(stream)?;
        match &id {
            b"DATA" => {
                let payload = sync_read_exact(stream, len as usize)?;
                let mut out = Vec::with_capacity((len as usize).saturating_mul(3));
                dec.push(&payload, &mut out)?;
                file.write_all(&out)?;
                on_progress(out.len() as u64);
            }
            b"DONE" => break,
            b"FAIL" => {
                let msg = sync_read_exact(stream, len as usize)?;
                crate::bail!("adb pull failed: {}", String::from_utf8_lossy(&msg));
            }
            _ => crate::bail!("unexpected sync id"),
        }
    }
    if !dec.is_finished() {
        crate::bail!("compressed stream ended before the LZ4 frame terminator");
    }
    Ok(())
}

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

#[cfg(test)]
mod tests {
    use super::*;

    /// Wire-level `-z lz4` pull: RCV2 flags, DATA slicing, decompression.
    #[test]
    fn pull_v2_lz4_wire_roundtrip() {
        use fs_toolkit::compress::lz4_stream::FrameEncoder;

        let dir = std::env::temp_dir().join("adb-rs-lz4-pull");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("out.bin");
        let data: Vec<u8> = (0..300_000usize).map(|i| (i % 251) as u8).collect();

        let expected = data.clone();
        let (mut client, mut dev) = crate::runtime::duplex(1 << 20);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"RCV2");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();
            assert_eq!(&path, b"/data/local/tmp/blob.bin");

            let mut setup = [0u8; 8];
            dev.read_exact(&mut setup).unwrap();
            assert_eq!(&setup[0..4], b"RCV2");
            assert_eq!(
                u32::from_le_bytes(setup[4..8].try_into().unwrap()),
                SYNC_FLAG_LZ4
            );

            let mut enc = FrameEncoder::new();
            let mut wire = Vec::new();
            wire.extend_from_slice(enc.header());
            enc.push(&expected, &mut wire);
            enc.finish(&mut wire);
            for piece in wire.chunks(SYNC_DATA_MAX) {
                dev.write_all(b"DATA").unwrap();
                dev.write_all(&(piece.len() as u32).to_le_bytes()).unwrap();
                dev.write_all(piece).unwrap();
            }
            dev.write_all(b"DONE").unwrap();
            dev.write_all(&0u32.to_le_bytes()).unwrap();
        });

        pull_file_v2_lz4(&mut client, "/data/local/tmp/blob.bin", &local, |_| {}).unwrap();
        dev_task.join().unwrap();
        assert_eq!(std::fs::read(&local).unwrap(), data);
    }
}
