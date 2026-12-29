//! `push:` file transfer (SEND/DATA/DONE over the `sync:` service).

use std::path::Path;

use crate::error::{Context, Result};
use std::fs::File;
use std::io::{Read, Write};

use crate::protocol::sync::{send_arg, sync_read_exact, sync_read_header, sync_write};

/// Maximum chunk size for a single `DATA` packet (64 KiB).
pub const SYNC_DATA_MAX: usize = 65536;

/// Send the terminating `DONE` sync message: an 8-byte header whose *length*
/// field carries the mtime (**little-endian**), with **no payload** — exactly
/// what AOSP's `sync_send` does (`msg.data.id = ID_DONE; msg.data.size =
/// htoll(mtime)`). A `sync_write(b"DONE", ...)` would be wrong here: it would
/// put the length in the header and emit an 8-byte payload the device never
/// reads, which desynchronises the next frame.
fn send_done<S: Write + Unpin>(stream: &mut S, mtime: u32) -> Result<()> {
    stream.write_all(b"DONE")?;
    stream.write_all(&mtime.to_le_bytes())?;
    Ok(())
}

/// Read the single terminal response after DONE. Only `OKAY` with a zero
/// length is success; treating DONE/DATA/unknown ids as success hides errors.
fn read_terminal_status<S: Read + Unpin>(stream: &mut S) -> Result<()> {
    let (id, len) = sync_read_header(stream)?;
    match &id {
        b"OKAY" if len == 0 => Ok(()),
        b"OKAY" => crate::bail!("adb push: OKAY response has nonzero length {len}"),
        b"FAIL" => {
            let msg = sync_read_exact(stream, len as usize)?;
            crate::bail!("adb push failed: {}", String::from_utf8_lossy(&msg));
        }
        other => crate::bail!("adb push: unexpected terminal response {other:?}"),
    }
}

/// Push a local file to `remote` on the device, reporting progress in bytes.
pub fn push_file<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let meta = std::fs::metadata(local).context("stat local file")?;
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

    // Small files are merged into one write: at the transport layer "one write = one WRTE frame",
    // and the device answers each WRTE with an OKAY. Sending SEND / DATA / DONE separately
    // adds two round-trips per file (4.7x slower for 1000 files in testing); merging matches official adb.
    if meta.len() <= SYNC_DATA_MAX as u64 {
        let data = std::fs::read(local)?;
        let mut buf = Vec::with_capacity(16 + arg.len() + data.len());
        append_sync(&mut buf, b"SEND", arg.as_bytes());
        append_sync(&mut buf, b"DATA", &data);
        buf.extend_from_slice(b"DONE");
        buf.extend_from_slice(&(mtime as u32).to_le_bytes());
        stream.write_all(&buf)?;
        on_progress(data.len() as u64);
        return read_terminal_status(stream);
    }

    sync_write(stream, b"SEND", arg.as_bytes())?;
    let mut file = File::open(local)?;
    let mut buf = vec![0u8; SYNC_DATA_MAX];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sync_write(stream, b"DATA", &buf[..n])?;
        // Per AOSP `SYNC.TXT` the server does NOT acknowledge individual DATA
        // chunks — it replies with a single OKAY (or FAIL) only after DONE.
        // Reading here would deadlock against a real adbd. We therefore only
        // check the terminal response below.
        on_progress(n as u64);
    }
    send_done(stream, mtime as u32)?;

    read_terminal_status(stream)
}

/// Per-chunk limit for `sendrecv_v2`: official adb uses 1 MiB.
pub const SYNC_DATA_V2_MAX: usize = 1024 * 1024;

/// `sendrecv_v2` push: `SND2 <path>` + `SND2 <mode><flags>`, followed by DATA/DONE.
///
/// `flags = 0` means no compression (AOSP's brotli/zstd need extra compressors
/// that are not implemented here; with flags=0 the device treats data as raw bytes).
pub fn push_file_v2<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    push_v2(stream, local, remote, false, false, on_progress)
}

/// `sendrecv_v2` push with explicit compression and dry-run flags.
///
/// `dry_run` sets [`SYNC_FLAG_DRY_RUN`]: adbd validates the transfer path and
/// consumes DATA/DONE without creating or modifying any file (AOSP
/// `handle_send_file` skips `adb_open`). The bytes still travel, matching the
/// official client's `adb push -n`.
pub fn push_file_v2_with<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    lz4: bool,
    dry_run: bool,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    push_v2(stream, local, remote, lz4, dry_run, on_progress)
}

fn push_v2<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    lz4: bool,
    dry_run: bool,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let meta = std::fs::metadata(local).context("stat local file")?;
    let mtime = mtime_of(&meta);
    let mut flags = if lz4 { SYNC_FLAG_LZ4 } else { 0 };
    if dry_run {
        flags |= SYNC_FLAG_DRY_RUN;
    }

    // The first is a standard sync message (id + length + path); the second is a bare
    // `sync_send_v2 {id, mode, flags}` -- **no length field** (verified on a real device;
    // adding a length makes adbd read it as `unknown flags`).
    let mut head = Vec::new();
    append_sync(&mut head, b"SND2", remote.as_bytes());
    head.extend_from_slice(b"SND2");
    head.extend_from_slice(&0o100644u32.to_le_bytes());
    head.extend_from_slice(&flags.to_le_bytes());
    stream.write_all(&head)?;

    let mut file = File::open(local)?;
    if lz4 {
        let mut enc = fs_toolkit::compress::lz4_stream::FrameEncoder::new();
        let mut wire = Vec::with_capacity(SYNC_DATA_V2_MAX + SYNC_DATA_MAX);
        wire.extend_from_slice(enc.header());
        let mut buf = vec![0u8; SYNC_DATA_V2_MAX];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            enc.push(&buf[..n], &mut wire);
            on_progress(n as u64);
            if wire.len() >= SYNC_DATA_V2_MAX {
                flush_compressed(stream, &mut wire)?;
            }
        }
        enc.finish(&mut wire);
        flush_compressed(stream, &mut wire)?;
        send_done(stream, mtime as u32)?;
        return read_terminal_status(stream);
    }

    // A single DATA message is still capped by SYNC_DATA_MAX (64 KiB), but several can be
    // packed into one write (one write becomes the largest possible WRTE); this is exactly
    // where official v2's 1 MiB frames come from.
    let mut buf = vec![0u8; SYNC_DATA_V2_MAX];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut batch = Vec::with_capacity(n + 8 * (n / SYNC_DATA_MAX + 1));
        for piece in buf[..n].chunks(SYNC_DATA_MAX) {
            append_sync(&mut batch, b"DATA", piece);
        }
        stream.write_all(&batch)?;
        on_progress(n as u64);
    }
    send_done(stream, mtime as u32)?;
    read_terminal_status(stream)
}

fn mtime_of(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Append one sync message (id + LE length + payload) to the buffer for batched writes.
fn append_sync(buf: &mut Vec<u8>, id: &[u8; 4], data: &[u8]) {
    buf.extend_from_slice(id);
    buf.extend_from_slice(&(data.len() as u32).to_le_bytes());
    buf.extend_from_slice(data);
}

/// Create a remote directory by sending a `SEND` whose path ends with `/`.
/// `adbd` interprets the S_IFDIR mode (0o40755 = 16877) as "make a directory"
/// and `mkdir -p`s the path.
pub fn push_dir<S: Read + Write + Unpin>(stream: &mut S, remote: &str) -> Result<()> {
    let dir = remote.trim_end_matches('/').to_string() + "/";
    let arg = send_arg(&dir, 0o40755);
    sync_write(stream, b"SEND", arg.as_bytes())?;
    send_done(stream, 0)?;
    read_terminal_status(stream)
}

/// Flags understood by `sync_send_v2` / `sync_recv_v2` (AOSP `SyncFlag`).
pub const SYNC_FLAG_LZ4: u32 = 2;
/// `sendrecv_v2_dry_run_send`: validate the transfer without storing it.
pub const SYNC_FLAG_DRY_RUN: u32 = 0x8000_0000;

/// `sendrecv_v2` push with LZ4 compression (`-z lz4`).
///
/// The whole file becomes a single LZ4 frame; frame bytes are sliced into
/// `DATA` messages at 64 KiB, exactly where the uncompressed path slices
/// plaintext. The device decodes the stream incrementally, so slice boundaries
/// never have to line up with frame blocks.
pub fn push_file_v2_lz4<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    on_progress: impl FnMut(u64),
) -> Result<()> {
    push_v2(stream, local, remote, true, false, on_progress)
}

/// Push a symbolic link: AOSP sends the link target (NUL-terminated) as the
/// DATA payload under the link's `lstat` mode (`S_IFLNK | perms`). adbd's
/// `handle_send_link` creates the symlink and applies the DONE timestamp with
/// `lutimes` (`fixed_push_symlink_timestamp`).
pub fn push_symlink<S: Read + Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    dry_run: bool,
    mut on_progress: impl FnMut(u64),
) -> Result<()> {
    let meta = std::fs::symlink_metadata(local).context("lstat local symlink")?;
    let mtime = mtime_of(&meta);
    let mode = symlink_mode(&meta);
    let mut payload = link_target_bytes(local)?;
    payload.push(0);

    if dry_run {
        let mut head = Vec::new();
        append_sync(&mut head, b"SND2", remote.as_bytes());
        head.extend_from_slice(b"SND2");
        head.extend_from_slice(&mode.to_le_bytes());
        head.extend_from_slice(&SYNC_FLAG_DRY_RUN.to_le_bytes());
        stream.write_all(&head)?;
    } else {
        let arg = send_arg(remote, mode);
        let mut buf = Vec::with_capacity(16 + arg.len() + payload.len());
        append_sync(&mut buf, b"SEND", arg.as_bytes());
        append_sync(&mut buf, b"DATA", &payload);
        buf.extend_from_slice(b"DONE");
        buf.extend_from_slice(&(mtime as u32).to_le_bytes());
        stream.write_all(&buf)?;
        on_progress(payload.len() as u64);
        return read_terminal_status(stream);
    }
    let mut batch = Vec::with_capacity(payload.len() + 8);
    append_sync(&mut batch, b"DATA", &payload);
    stream.write_all(&batch)?;
    on_progress(payload.len() as u64);
    send_done(stream, mtime as u32)?;
    read_terminal_status(stream)
}

#[cfg(unix)]
fn symlink_mode(meta: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode()
}

#[cfg(not(unix))]
fn symlink_mode(_meta: &std::fs::Metadata) -> u32 {
    // Windows has no POSIX mode bits; use the canonical S_IFLNK|0777 value.
    0o120777
}

#[cfg(unix)]
fn link_target_bytes(path: &Path) -> Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    Ok(std::fs::read_link(path)?.as_os_str().as_bytes().to_vec())
}

#[cfg(not(unix))]
fn link_target_bytes(path: &Path) -> Result<Vec<u8>> {
    Ok(std::fs::read_link(path)?
        .to_string_lossy()
        .into_owned()
        .into_bytes())
}

/// Emit buffered frame bytes as a batch of `DATA` messages and clear the buffer.
fn flush_compressed<S: Write + Unpin>(stream: &mut S, wire: &mut Vec<u8>) -> Result<()> {
    if wire.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::with_capacity(wire.len() + 8 * (wire.len() / SYNC_DATA_MAX + 1));
    for piece in wire.chunks(SYNC_DATA_MAX) {
        append_sync(&mut batch, b"DATA", piece);
    }
    stream.write_all(&batch)?;
    wire.clear();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The push wire format must match AOSP exactly: SEND arg `<remote>,<mode>`
    /// (decimal st_mode, comma separator), DATA chunks, then a DONE whose
    /// length field is the mtime and which has NO payload.
    #[test]
    fn push_file_wire_format_matches_aosp() {
        let dir = std::env::temp_dir().join("adb-rs-push-test");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("hello.txt");
        std::fs::write(&local, b"hello world").unwrap();

        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            // SEND
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"SEND");
            // Wire length is little-endian.
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut arg = vec![0u8; len];
            dev.read_exact(&mut arg).unwrap();
            let arg = String::from_utf8(arg).unwrap();
            // AOSP do_send semantics: split at the LAST comma, strtoul.
            let comma = arg.rfind(',').expect("missing , in ID_SEND");
            assert_eq!(&arg[..comma], "/data/local/tmp/hello.txt");
            let mode: u32 = arg[comma + 1..].parse().unwrap();
            assert_eq!(mode, 0o100644);
            // DATA chunk
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DATA");
            let dlen = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut data = vec![0u8; dlen];
            dev.read_exact(&mut data).unwrap();
            assert_eq!(&data, b"hello world");
            // AOSP: no OKAY after DATA. The device only replies after DONE.
            // DONE: header-only, length field = mtime
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DONE");
            let mtime = u32::from_le_bytes(h[4..8].try_into().unwrap());
            assert!(mtime > 0);
            dev.write_all(b"OKAY\0\0\0\0").unwrap();
        });

        let mut total = 0u64;
        push_file(&mut client, &local, "/data/local/tmp/hello.txt", |n| {
            total += n
        })
        .unwrap();
        assert_eq!(total, 11);
        dev_task.join().unwrap();
        let _ = std::fs::remove_file(&local);
    }

    #[test]
    fn terminal_status_rejects_non_okay_response() {
        let (mut client, mut dev) = crate::runtime::duplex(64);
        let dev_task = std::thread::spawn(move || {
            dev.write_all(b"DONE\0\0\0\0").unwrap();
        });
        assert!(read_terminal_status(&mut client).is_err());
        dev_task.join().unwrap();
    }

    #[test]
    fn push_dir_wire_format_matches_aosp() {
        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            // SEND "<dir>/",16877
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"SEND");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut arg = vec![0u8; len];
            dev.read_exact(&mut arg).unwrap();
            let arg = String::from_utf8(arg).unwrap();
            let comma = arg.rfind(',').unwrap();
            assert_eq!(&arg[..comma], "/data/local/tmp/newdir/");
            assert_eq!(arg[comma + 1..].parse::<u32>().unwrap(), 0o40755);
            // DONE (length 0)
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DONE");
            assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 0);
            dev.write_all(b"OKAY\0\0\0\0").unwrap();
        });
        push_dir(&mut client, "/data/local/tmp/newdir").unwrap();
        dev_task.join().unwrap();
    }
    /// Wire-level `-z lz4` push: SND2 flags, frame slicing into DATA, DONE.
    #[test]
    fn push_v2_lz4_wire_roundtrip() {
        use fs_toolkit::compress::lz4_stream::FrameDecoder;

        let dir = std::env::temp_dir().join("adb-rs-lz4-push");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("blob.bin");
        let data: Vec<u8> = (0..300_000usize).map(|i| (i % 251) as u8).collect();
        std::fs::write(&local, &data).unwrap();

        let expected = data.clone();
        let (mut client, mut dev) = crate::runtime::duplex(1 << 20);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"SND2");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();
            assert_eq!(&path, b"/data/local/tmp/blob.bin");

            let mut setup = [0u8; 12];
            dev.read_exact(&mut setup).unwrap();
            assert_eq!(&setup[0..4], b"SND2");
            assert_eq!(
                u32::from_le_bytes(setup[4..8].try_into().unwrap()),
                0o100644
            );
            assert_eq!(
                u32::from_le_bytes(setup[8..12].try_into().unwrap()),
                SYNC_FLAG_LZ4
            );

            let mut dec = FrameDecoder::new();
            let mut plain = Vec::new();
            loop {
                let mut hdr = [0u8; 8];
                dev.read_exact(&mut hdr).unwrap();
                let size = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                if &hdr[0..4] == b"DATA" {
                    let mut payload = vec![0u8; size];
                    dev.read_exact(&mut payload).unwrap();
                    dec.push(&payload, &mut plain).unwrap();
                } else if &hdr[0..4] == b"DONE" {
                    break;
                } else {
                    panic!(
                        "unexpected sync id {:?}",
                        String::from_utf8_lossy(&hdr[0..4])
                    );
                }
            }
            assert!(dec.is_finished(), "frame end mark missing");
            assert_eq!(plain, expected);
            dev.write_all(b"OKAY\x00\x00\x00\x00").unwrap();
        });

        push_file_v2_lz4(&mut client, &local, "/data/local/tmp/blob.bin", |_| {}).unwrap();
        dev_task.join().unwrap();
    }

    #[test]
    fn dry_run_sets_snd2_flag_and_keeps_data_flow() {
        let dir = std::env::temp_dir().join("adb-rs-dry-run");
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("dry.txt");
        std::fs::write(&local, b"not stored").unwrap();
        let (mut client, mut dev) = crate::runtime::duplex(4096);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"SND2");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();
            assert_eq!(&path, b"/data/local/tmp/dry.txt");
            let mut setup = [0u8; 12];
            dev.read_exact(&mut setup).unwrap();
            assert_eq!(&setup[0..4], b"SND2");
            assert_eq!(
                u32::from_le_bytes(setup[8..12].try_into().unwrap()),
                SYNC_FLAG_DRY_RUN
            );
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DATA");
            let n = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut body = vec![0u8; n];
            dev.read_exact(&mut body).unwrap();
            assert_eq!(&body, b"not stored");
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DONE");
            dev.write_all(b"OKAY\0\0\0\0").unwrap();
        });
        push_file_v2_with(
            &mut client,
            &local,
            "/data/local/tmp/dry.txt",
            false,
            true,
            |_| {},
        )
        .unwrap();
        dev_task.join().unwrap();
        let _ = std::fs::remove_file(&local);
    }

    #[cfg(unix)]
    #[test]
    fn push_symlink_uses_link_mode_and_target_payload() {
        let dir = std::env::temp_dir().join("adb-rs-push-link");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let local = dir.join("link");
        std::os::unix::fs::symlink("target-name", &local).unwrap();
        let (mut client, mut dev) = crate::runtime::duplex(4096);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"SEND");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut arg = vec![0u8; len];
            dev.read_exact(&mut arg).unwrap();
            let arg = String::from_utf8(arg).unwrap();
            let (path, mode) = arg.rsplit_once(',').unwrap();
            assert_eq!(path, "/data/local/tmp/link");
            assert_eq!(mode.parse::<u32>().unwrap() & 0o170000, 0o120000);
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DATA");
            let n = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut body = vec![0u8; n];
            dev.read_exact(&mut body).unwrap();
            assert_eq!(&body, b"target-name\0");
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"DONE");
            dev.write_all(b"OKAY\0\0\0\0").unwrap();
        });
        push_symlink(&mut client, &local, "/data/local/tmp/link", false, |_| {}).unwrap();
        dev_task.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
