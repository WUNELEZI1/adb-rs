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
//! The functions are generic over any `Read + Write` so they can be
//! unit-tested against an in-memory pipe rather than a real device socket.

use crate::error::Result;
use std::io::{Read, Write};

/// Write a sync header + payload.
pub(crate) fn sync_write<S: Write + Unpin>(
    stream: &mut S,
    id: &[u8; 4],
    data: &[u8],
) -> Result<()> {
    let len = u32::try_from(data.len())
        .map_err(|_| crate::anyhow!("sync payload exceeds u32 length: {}", data.len()))?;
    // Single write: callers forward with "one write = one WRTE frame"; splitting would produce
    // two fragmented 4-byte frames (tolerated by devices, but unnecessary).
    let mut buf = Vec::with_capacity(8 + data.len());
    buf.extend_from_slice(id);
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(data);
    stream.write_all(&buf)?;
    Ok(())
}

/// Read a sync header, returning the 4-byte ID and payload length.
pub(crate) fn sync_read_header<S: Read + Unpin>(stream: &mut S) -> Result<([u8; 4], u32)> {
    let mut h = [0u8; 8];
    stream.read_exact(&mut h)?;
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
pub(crate) fn sync_read_exact<S: Read + Unpin>(stream: &mut S, n: usize) -> Result<Vec<u8>> {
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
        stream.read_exact(&mut buf)?;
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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirEntry {
    pub name: String,
    pub mode: u32,
    pub size: u64,
    pub mtime: u64,
    /// These fields are only provided by `ls_v2` (DENT2); v1 leaves them at 0.
    pub uid: u32,
    pub gid: u32,
    pub nlink: u32,
    pub dev: u64,
    pub ino: u64,
}

impl DirEntry {
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    pub fn is_file(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }
    /// DENT2 already carries size/mtime/mode, usable as a stat result and saving a STAT round-trip.
    pub fn as_stat(&self) -> FileStat {
        FileStat {
            mode: self.mode,
            size: self.size,
            mtime: self.mtime,
        }
    }
}

/// Stat a remote path. Returns mode/size/mtime.
pub fn sync_stat<S: Read + Write + Unpin>(stream: &mut S, path: &str) -> Result<FileStat> {
    sync_write(stream, b"STAT", path.as_bytes())?;
    // AOSP's `sync_stat_v1` is a fixed struct {id, mode, size, mtime} with **no**
    // length field (see file_sync_protocol.h). Parsing it as id+len+body would read
    // mode (e.g. 0x81b6 = 33206) as the body length and wait for tens of KB.
    let mut id = [0u8; 4];
    stream.read_exact(&mut id)?;
    match &id {
        b"STAT" => {
            let body = sync_read_exact(stream, 12)?;
            parse_stat(&body)
        }
        b"FAIL" => {
            let mut l = [0u8; 4];
            stream.read_exact(&mut l)?;
            let msg = sync_read_exact(stream, u32::from_le_bytes(l) as usize)?;
            bail!("sync STAT failed: {}", String::from_utf8_lossy(&msg));
        }
        other => bail!("sync_stat: unexpected id {other:?}"),
    }
}

/// `stat_v2` (`STA2`): fixed 72-byte structure with size/mtime/mode.
///
/// Compared with v1 it yields a 64-bit size and a full error code in a single round-trip.
pub fn sync_stat_v2<S: Read + Write + Unpin>(stream: &mut S, path: &str) -> Result<FileStat> {
    sync_write(stream, b"STA2", path.as_bytes())?;
    let mut id = [0u8; 4];
    stream.read_exact(&mut id)?;
    if &id == b"FAIL" {
        let mut l = [0u8; 4];
        stream.read_exact(&mut l)?;
        let msg = sync_read_exact(stream, u32::from_le_bytes(l) as usize)?;
        bail!("sync STA2 failed: {}", String::from_utf8_lossy(&msg));
    }
    if &id != b"STA2" {
        bail!("sync_stat_v2: unexpected id {id:?}");
    }
    // error(4) dev(8) ino(8) mode(4) nlink(4) uid(4) gid(4) size(8) atime(8)
    // mtime(8) ctime(8) -- 68 bytes after the id.
    let body = sync_read_exact(stream, 68)?;
    let u32le = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let u64le = |o: usize| u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
    let err = u32le(0);
    if err != 0 {
        crate::bail!("sync STA2 failed: {path}: errno {err}");
    }
    Ok(FileStat {
        mode: u32le(20),
        size: u64le(36),
        mtime: u64le(52),
    })
}

/// List a remote directory. Returns one [`DirEntry`] per child (`.` and `..`
/// are filtered out by most devices, but we drop them defensively too).
pub fn sync_list<S: Read + Write + Unpin>(stream: &mut S, path: &str) -> Result<Vec<DirEntry>> {
    sync_write(stream, b"LIST", path.as_bytes())?;
    let mut out = Vec::new();
    loop {
        let mut id = [0u8; 4];
        stream.read_exact(&mut id)?;
        match &id {
            // `sync_dent_v1` has a 20-byte fixed header and DONE zero-fills the same struct,
            // so the remaining 16 bytes must be consumed or later frames desynchronise.
            b"DONE" => {
                let _ = sync_read_exact(stream, 16)?;
                break;
            }
            b"DENT" => {
                let hdr = sync_read_exact(stream, 16)?;
                let name_len = u32::from_le_bytes(hdr[12..16].try_into().unwrap()) as usize;
                let name = sync_read_exact(stream, name_len)?;
                let mut body = Vec::with_capacity(16 + name_len);
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&name);
                // Keep "." and "..": official `adb ls` lists them; recursive callers
                // are responsible for skipping them to avoid infinite recursion.
                out.push(parse_dent(&body)?);
            }
            b"FAIL" => {
                let mut l = [0u8; 4];
                stream.read_exact(&mut l)?;
                let msg = sync_read_exact(stream, u32::from_le_bytes(l) as usize)?;
                bail!("sync LIST failed: {}", String::from_utf8_lossy(&msg));
            }
            other => bail!("sync_list: unexpected id {other:?}"),
        }
    }
    Ok(out)
}

/// `ls_v2` listing (`LIS2`/`DNT2`): AOSP `sync_dent_v2` is a **72-byte** fixed header
/// after the id (error4 dev8 ino8 mode4 nlink4 uid4 gid4 size8 atime8 mtime8 ctime8
/// namelen4) followed by the name; `DONE` zero-fills the same struct. Unlike v1's 20-byte
/// DENT, a wrong length desynchronises subsequent frames.
pub fn sync_list_v2<S: Read + Write + Unpin>(stream: &mut S, path: &str) -> Result<Vec<DirEntry>> {
    sync_write(stream, b"LIS2", path.as_bytes())?;
    let mut out = Vec::new();
    loop {
        let mut id = [0u8; 4];
        stream.read_exact(&mut id)?;
        match &id {
            b"DONE" => {
                // DENT2's DONE is a zeroed sync_dent_v2: 72 bytes after the id.
                let _ = sync_read_exact(stream, 72)?;
                break;
            }
            b"DNT2" => {
                let hdr = sync_read_exact(stream, 72)?;
                let name_len = u32::from_le_bytes(hdr[68..72].try_into().unwrap()) as usize;
                let name = sync_read_exact(stream, name_len)?;
                let mut body = Vec::with_capacity(72 + name_len);
                body.extend_from_slice(&hdr);
                body.extend_from_slice(&name);
                out.push(parse_dent_v2(&body)?);
            }
            b"FAIL" => {
                let mut l = [0u8; 4];
                stream.read_exact(&mut l)?;
                let msg = sync_read_exact(stream, u32::from_le_bytes(l) as usize)?;
                bail!("sync LIST_V2 failed: {}", String::from_utf8_lossy(&msg));
            }
            other => bail!("sync_list_v2: unexpected id {other:?}"),
        }
    }
    Ok(out)
}

/// Send `QUIT` to gracefully close the `sync:` session.
pub fn sync_quit<S: Write + Unpin>(stream: &mut S) -> Result<()> {
    sync_write(stream, b"QUIT", &[])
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
        .ok_or_else(|| crate::anyhow!("sync DENT name length overflow"))?;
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
        ..Default::default()
    })
}

/// Parse a `DNT2` payload: `sync_dent_v2` 72-byte header followed by the name.
pub(crate) fn parse_dent_v2(body: &[u8]) -> Result<DirEntry> {
    if body.len() < 72 {
        bail!("sync DENT2 payload too short ({} bytes)", body.len());
    }
    let u32le = |o: usize| u32::from_le_bytes(body[o..o + 4].try_into().unwrap());
    let u64le = |o: usize| u64::from_le_bytes(body[o..o + 8].try_into().unwrap());
    let error = u32le(0);
    if error != 0 {
        crate::bail!("sync DENT2 entry error: errno {error}");
    }
    let mode = u32le(20);
    let size = u64le(36);
    let mtime = u64le(52);
    let name_len = u32le(68) as usize;
    let end = 72usize
        .checked_add(name_len)
        .ok_or_else(|| crate::anyhow!("sync DENT2 name length overflow"))?;
    if end > body.len() {
        bail!(
            "sync DENT2 name is truncated (declared {name_len} bytes, have {})",
            body.len() - 72
        );
    }
    Ok(DirEntry {
        name: String::from_utf8_lossy(&body[72..end]).into_owned(),
        mode,
        size,
        mtime,
        uid: u32le(28),
        gid: u32le(32),
        nlink: u32le(24),
        dev: u64le(4),
        ino: u64le(12),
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

/// Sync extensions supported by the device (from the CNXN banner).
#[derive(Clone, Copy, Default)]
pub struct SyncCaps {
    pub stat_v2: bool,
    pub sendrecv_v2: bool,
    pub sendrecv_v2_lz4: bool,
    pub ls_v2: bool,
}

impl SyncCaps {
    pub fn from_features(features: &[String]) -> Self {
        Self {
            stat_v2: features.iter().any(|f| f == "stat_v2"),
            sendrecv_v2: features.iter().any(|f| f == "sendrecv_v2"),
            sendrecv_v2_lz4: features.iter().any(|f| f == "sendrecv_v2_lz4"),
            ls_v2: features.iter().any(|f| f == "ls_v2"),
        }
    }

    pub fn stat<S: std::io::Read + std::io::Write + Unpin>(
        &self,
        stream: &mut S,
        path: &str,
    ) -> Result<FileStat> {
        if self.stat_v2 {
            sync_stat_v2(stream, path)
        } else {
            sync_stat(stream, path)
        }
    }

    /// List a directory per device capability: use `LIS2` when `ls_v2` is supported, else v1 `LIST`.
    pub fn list<S: std::io::Read + std::io::Write + Unpin>(
        &self,
        stream: &mut S,
        path: &str,
    ) -> Result<Vec<DirEntry>> {
        if self.ls_v2 {
            sync_list_v2(stream, path)
        } else {
            sync_list(stream, path)
        }
    }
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

    #[test]
    fn stat_roundtrip_over_pipe() {
        // Build a fake device response on an in-memory pipe and ensure
        // sync_stat parses it.
        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            // Read the STAT request (id + len + path) and echo a STAT reply.
            // The wire length is little-endian (AOSP SYNC.TXT).
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();
            assert_eq!(&path, b"/data/local/tmp");
            // Reply: `sync_stat_v1` is a fixed 16-byte struct
            // {id, mode, size, mtime} — no length field (AOSP
            // file_sync_protocol.h). Verified against adbd on API 30.
            let mut reply = vec![0u8; 16];
            reply[0..4].copy_from_slice(b"STAT");
            reply[4..8].copy_from_slice(&0o100644u32.to_le_bytes());
            reply[8..12].copy_from_slice(&42u32.to_le_bytes());
            reply[12..16].copy_from_slice(&9u32.to_le_bytes());
            dev.write_all(&reply).unwrap();
        });
        let st = sync_stat(&mut client, "/data/local/tmp").unwrap();
        assert_eq!(st.mode, 0o100644);
        assert_eq!(st.size, 42);
        assert_eq!(st.mtime, 9);
        dev_task.join().unwrap();
    }

    #[test]
    fn list_parses_dent_and_consumes_full_done() {
        // DENT/DONE are `sync_dent_v1` (20-byte fixed header), while RECV's
        // DONE is `sync_data` (8 bytes). Getting this wrong desynchronises
        // the stream, so pin the exact sizes here.
        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();

            let mut out = Vec::new();
            for (name, mode) in [("file.txt", 0o100644u32), ("sub", 0o040755u32)] {
                out.extend_from_slice(b"DENT");
                out.extend_from_slice(&mode.to_le_bytes());
                out.extend_from_slice(&7u32.to_le_bytes());
                out.extend_from_slice(&11u32.to_le_bytes());
                out.extend_from_slice(&(name.len() as u32).to_le_bytes());
                out.extend_from_slice(name.as_bytes());
            }
            // DONE: 20 bytes total, not 8.
            out.extend_from_slice(b"DONE");
            out.extend_from_slice(&[0u8; 16]);
            dev.write_all(&out).unwrap();
        });
        let entries = sync_list(&mut client, "/sdcard").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "file.txt");
        assert!(entries[0].is_file());
        assert_eq!(entries[1].name, "sub");
        assert!(entries[1].is_dir());
        dev_task.join().unwrap();
    }

    #[test]
    fn dent2_payload_parses_all_fields() {
        // sync_dent_v2 header (72 bytes after id):
        // error4 dev8 ino8 mode4 nlink4 uid4 gid4 size8 atime8 mtime8 ctime8 namelen4
        let mut b = vec![0u8; 72];
        let put32 =
            |o: usize, v: u32, b: &mut Vec<u8>| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        let put64 =
            |o: usize, v: u64, b: &mut Vec<u8>| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
        put32(0, 0, &mut b); // error
        put64(4, 0x800, &mut b); // dev
        put64(12, 0x1234, &mut b); // ino
        put32(20, 0o100644, &mut b); // mode
        put32(24, 2, &mut b); // nlink
        put32(28, 1000, &mut b); // uid
        put32(32, 1001, &mut b); // gid
        put64(36, 4096, &mut b); // size
        put64(52, 1_700_000_000, &mut b); // mtime
        put32(68, 8, &mut b); // namelen
        b.extend_from_slice(b"file.txt");
        let e = parse_dent_v2(&b).unwrap();
        assert_eq!(e.name, "file.txt");
        assert_eq!(e.mode, 0o100644);
        assert_eq!(e.size, 4096);
        assert_eq!(e.mtime, 1_700_000_000);
        assert_eq!(e.uid, 1000);
        assert_eq!(e.gid, 1001);
        assert_eq!(e.nlink, 2);
        assert_eq!(e.dev, 0x800);
        assert_eq!(e.ino, 0x1234);
        assert!(e.is_file());
        let st = e.as_stat();
        assert_eq!((st.mode, st.size, st.mtime), (e.mode, 4096, 1_700_000_000));
    }

    #[test]
    fn dent2_rejects_short_and_error_entries() {
        assert!(parse_dent_v2(&[0u8; 40]).is_err());
        let mut b = vec![0u8; 72];
        b[0..4].copy_from_slice(&2u32.to_le_bytes()); // errno 2
        assert!(parse_dent_v2(&b).is_err());
        let mut b = vec![0u8; 72];
        b[68..72].copy_from_slice(&100u32.to_le_bytes());
        b.extend_from_slice(b"short");
        assert!(parse_dent_v2(&b).is_err());
    }

    #[test]
    fn list_v2_parses_dent2_and_consumes_full_done() {
        // DNT2/DONE are sync_dent_v2 (72-byte header after id) — pin the exact
        // size so a future change cannot desynchronise the stream.
        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            assert_eq!(&h[0..4], b"LIS2");
            let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
            let mut path = vec![0u8; len];
            dev.read_exact(&mut path).unwrap();
            assert_eq!(&path, b"/sdcard");

            let mut out = Vec::new();
            for name in ["a.txt", "sub"] {
                let mut ent = Vec::new();
                ent.extend_from_slice(b"DNT2");
                ent.extend_from_slice(&[0u8; 72]);
                ent[4 + 20..4 + 24].copy_from_slice(&0o100644u32.to_le_bytes());
                ent[4 + 36..4 + 44].copy_from_slice(&10u64.to_le_bytes());
                ent[4 + 68..4 + 72].copy_from_slice(&(name.len() as u32).to_le_bytes());
                ent.extend_from_slice(name.as_bytes());
                out.extend_from_slice(&ent);
            }
            // DONE: 76 bytes total (id + 72 zero bytes).
            out.extend_from_slice(b"DONE");
            out.extend_from_slice(&[0u8; 72]);
            dev.write_all(&out).unwrap();
        });
        let entries = sync_list_v2(&mut client, "/sdcard").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "a.txt");
        assert_eq!(entries[0].size, 10);
        assert_eq!(entries[1].name, "sub");
        dev_task.join().unwrap();
    }

    #[test]
    fn list_reports_device_failure() {
        let (mut client, mut dev) = crate::runtime::duplex(1024);
        let dev_task = std::thread::spawn(move || {
            let mut h = [0u8; 8];
            dev.read_exact(&mut h).unwrap();
            let mut msg = vec![0u8; u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize];
            dev.read_exact(&mut msg).unwrap();
            let reason = b"Permission denied";
            let mut out = Vec::new();
            out.extend_from_slice(b"FAIL");
            out.extend_from_slice(&(reason.len() as u32).to_le_bytes());
            out.extend_from_slice(reason);
            dev.write_all(&out).unwrap();
        });
        let err = sync_list(&mut client, "/data").unwrap_err().to_string();
        assert!(err.contains("Permission denied"), "{err}");
        dev_task.join().unwrap();
    }
}
