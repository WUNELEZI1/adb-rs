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
    let put32 = |o: usize, v: u32, b: &mut Vec<u8>| b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    let put64 = |o: usize, v: u64, b: &mut Vec<u8>| b[o..o + 8].copy_from_slice(&v.to_le_bytes());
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
