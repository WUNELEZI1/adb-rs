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

    // 小文件合并成一次 write：transport 层「一次 write = 一个 WRTE 帧」，
    // 设备对每个 WRTE 回一个 OKAY。分开发 SEND / DATA / DONE 会让每个小文件
    // 多出两次往返（1000 个文件实测慢 4.7 倍）；合并后与官方 adb 一致。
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

/// `sendrecv_v2` 的单块上限：官方 adb 用 1 MiB。
pub const SYNC_DATA_V2_MAX: usize = 1024 * 1024;

/// `sendrecv_v2` 推送：`SND2 <path>` + `SND2 <mode><flags>`，随后 DATA/DONE。
///
/// `flags = 0` 表示不压缩（AOSP 的 brotli/lz4/zstd 都需要额外的压缩器，
/// 这里不实现；设备在 flags=0 时按原始字节处理）。
pub fn push_file_v2<S: Read + Write + Unpin>(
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

    // 第一条是标准 sync 消息（id + 长度 + path）；第二条是裸结构
    // `sync_send_v2 {id, mode, flags}` —— **没有长度字段**（真机实测，
    // 加长度会被 adbd 读成 `unknown flags`）。
    let mut head = Vec::new();
    append_sync(&mut head, b"SND2", remote.as_bytes());
    head.extend_from_slice(b"SND2");
    head.extend_from_slice(&0o100644u32.to_le_bytes());
    head.extend_from_slice(&0u32.to_le_bytes());
    stream.write_all(&head)?;

    // 单个 DATA 消息仍受 SYNC_DATA_MAX(64 KiB) 限制，但可以把多条拼进
    // 一次 write（一次 write 会合并成尽量大的 WRTE），这正是官方 v2 的
    // 1 MiB 帧的来源。
    let mut file = File::open(local)?;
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

/// 把一条 sync 消息（id + LE 长度 + 负载）追加到缓冲区，供合并写出。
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

        let (mut client, mut dev) = crate::rt::duplex(1024);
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
        let (mut client, mut dev) = crate::rt::duplex(64);
        let dev_task = std::thread::spawn(move || {
            dev.write_all(b"DONE\0\0\0\0").unwrap();
        });
        assert!(read_terminal_status(&mut client).is_err());
        dev_task.join().unwrap();
    }

    #[test]
    fn push_dir_wire_format_matches_aosp() {
        let (mut client, mut dev) = crate::rt::duplex(1024);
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
}
