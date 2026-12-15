use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;

#[test]
fn stream_reader_try_read_distinguishes_end_from_would_block() {
    // Batched-write correctness relies on the three states: the end signal (Some(None)) must not be treated as empty
    // or the outer loop blocks forever. Verified by constructing the channel directly.
    let (tx, rx) = mpsc::channel(16);
    let mut reader = StreamReader { in_rx: rx };
    // no data yet
    assert!(matches!(reader.try_read(), TryRead::WouldBlock));
    // data chunk
    tx.send(Some(b"chunk".to_vec())).unwrap();
    match reader.try_read() {
        TryRead::Data(d) => assert_eq!(d, b"chunk"),
        other => panic!("expected Data, got {other:?}"),
    }
    // end-of-stream signal: must report End, not WouldBlock/Data
    tx.send(None).unwrap();
    assert!(matches!(reader.try_read(), TryRead::End));
    // a closed channel also reports End
    drop(tx);
    assert!(matches!(reader.try_read(), TryRead::End));
}

/// Read one full ADB frame from the actor's output channel.
fn recv_frame(rx: &mut mpsc::Receiver<Vec<u8>>) -> AdbMessage {
    let mut buf = Vec::new();
    loop {
        let b = rx.recv().expect("actor channel closed");
        buf.extend_from_slice(&b);
        match decode_message(&buf) {
            DecodeOutcome::Ok(msg, _) => return msg,
            DecodeOutcome::Incomplete => {}
            DecodeOutcome::Invalid => panic!("invalid frame"),
        }
    }
}

/// A device-initiated OPEN (reverse) must be bridged to the host-side TCP
/// target with full bidirectional data flow, without any real device.
#[test]
fn reverse_open_bridges_to_host_tcp() {
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let spec = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());

        let (raw_tx, raw_rx) = mpsc::channel::<Vec<u8>>(64);
        let (host_tx, host_rx) = mpsc::channel::<Vec<u8>>(64);
        let auth = Arc::new(AuthKey::generate().unwrap());
        let conn = spawn_connection(raw_rx, host_tx, 4096, auth).unwrap();
        let _keep = conn;

        // Device handshake: answer our CNXN with its own.
        raw_tx
            .send(AdbMessage::new(A_CNXN, ADB_VERSION, 4096, b"device::test".to_vec()).encode())
            .unwrap();

        // Device opens a reverse stream toward `spec`.
        raw_tx
            .send(AdbMessage::new(A_OPEN, 99, 0, spec.into_bytes()).encode())
            .unwrap();

        // Expect OKAY(local_id, 99).
        let mut frames = host_rx;
        let mut local_id = 0;
        for _ in 0..4 {
            let m = recv_frame(&mut frames);
            if m.command == A_OKAY && m.arg1 == 99 {
                local_id = m.arg0;
                break;
            }
        }
        assert_ne!(local_id, 0, "actor never acknowledged the reverse OPEN");

        // The bridge task connects to our listener.
        let (mut target, _) = listener.accept().unwrap();

        // Host target -> device.
        target.write_all(b"hello").unwrap();
        let m = recv_frame(&mut frames);
        assert_eq!(m.command, A_WRTE, "expected WRTE, got {:?}", m.command);
        assert_eq!(m.arg0, local_id);
        assert_eq!(m.arg1, 99);
        assert_eq!(&m.data, b"hello");

        // Device -> host target.
        raw_tx
            .send(AdbMessage::new(A_WRTE, 99, local_id, b"world".to_vec()).encode())
            .unwrap();
        let mut buf = [0u8; 8];
        let n = target.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"world");
    }
}

#[test]
fn unknown_key_pairing_sends_public_key_after_rejected_signature() {
    {
        let (device_tx, raw_rx) = mpsc::channel::<Vec<u8>>(64);
        let (host_tx, mut host_rx) = mpsc::channel::<Vec<u8>>(64);
        let auth = Arc::new(AuthKey::generate().unwrap());
        let conn = spawn_connection(raw_rx, host_tx, 4096, auth).unwrap();

        let cnxn = recv_frame(&mut host_rx);
        assert_eq!(cnxn.command, A_CNXN);
        assert_eq!(cnxn.data.last(), Some(&0));

        device_tx
            .send(AdbMessage::new(A_AUTH, ADB_AUTH_TOKEN, 0, vec![1; 20]).encode())
            .unwrap();
        let signature = recv_frame(&mut host_rx);
        assert_eq!(signature.command, A_AUTH);
        assert_eq!(signature.arg0, ADB_AUTH_SIGNATURE);

        // A fresh challenge after a signature means the key was rejected.
        device_tx
            .send(AdbMessage::new(A_AUTH, ADB_AUTH_TOKEN, 0, vec![2; 20]).encode())
            .unwrap();
        let public_key = recv_frame(&mut host_rx);
        assert_eq!(public_key.command, A_AUTH);
        assert_eq!(public_key.arg0, ADB_AUTH_RSAPUBLICKEY);
        assert_eq!(public_key.data.last(), Some(&0));
        let text = std::str::from_utf8(&public_key.data[..public_key.data.len() - 1]).unwrap();
        assert_eq!(text.split_whitespace().next().unwrap().len(), 700);

        // Once authorized, a new challenge is signed normally again.
        device_tx
            .send(AdbMessage::new(A_AUTH, ADB_AUTH_TOKEN, 0, vec![3; 20]).encode())
            .unwrap();
        let signature = recv_frame(&mut host_rx);
        assert_eq!(signature.arg0, ADB_AUTH_SIGNATURE);
        conn.shutdown();
    }
}

#[test]
fn open_service_is_nul_terminated() {
    {
        let (device_tx, raw_rx) = mpsc::channel::<Vec<u8>>(64);
        let (host_tx, mut host_rx) = mpsc::channel::<Vec<u8>>(64);
        let auth = Arc::new(AuthKey::generate().unwrap());
        let conn = spawn_connection(raw_rx, host_tx, 4096, auth).unwrap();
        let _ = recv_frame(&mut host_rx);
        device_tx
            .send(AdbMessage::new(A_CNXN, ADB_VERSION, 4096, b"device::test\0".to_vec()).encode())
            .unwrap();

        let stream = conn.open_stream("shell:echo ok").unwrap();
        let open = recv_frame(&mut host_rx);
        assert_eq!(open.command, A_OPEN);
        assert_eq!(open.data, b"shell:echo ok\0");
        stream.close();
        conn.shutdown();
    }
}

#[test]
fn decode_rejects_implausible_data_len() {
    // A header whose magic checks out but whose declared data length is
    // absurdly large must be rejected as Invalid (not Incomplete), so a
    // misaligned stream cannot wedge the actor waiting for bytes that will
    // never arrive.
    let mut hdr = [0u8; 24];
    let command = A_CNXN;
    hdr[0..4].copy_from_slice(&command.to_le_bytes());
    // 8 MiB >> the 4 MiB defensive cap.
    hdr[12..16].copy_from_slice(&(8u32 * 1024 * 1024).to_le_bytes());
    let magic = command ^ 0xffff_ffff;
    hdr[20..24].copy_from_slice(&magic.to_le_bytes());
    assert!(matches!(decode_message(&hdr), DecodeOutcome::Invalid));
}

#[test]
fn decode_incomplete_when_short() {
    assert!(matches!(
        decode_message(&[0u8; 10]),
        DecodeOutcome::Incomplete
    ));
}

#[test]
fn decode_invalid_on_bad_magic() {
    let mut hdr = [0u8; 24];
    // Wrong magic (not command ^ 0xffffffff) must be rejected.
    hdr[0..4].copy_from_slice(&A_CNXN.to_le_bytes());
    hdr[20..24].copy_from_slice(&0u32.to_le_bytes());
    assert!(matches!(decode_message(&hdr), DecodeOutcome::Invalid));
}
/// A device can send arbitrary bytes; classification must never panic.
#[test]
fn decode_survives_random_input() {
    let mut state = 0x243F_6A88u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    for len in 0..256usize {
        for _ in 0..4 {
            let buf: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
            let _ = decode_message(&buf);
        }
    }
    // A well-formed header with a bad checksum must classify as Invalid.
    let mut buf = Vec::new();
    buf.extend_from_slice(&A_CNXN.to_le_bytes());
    buf.extend_from_slice(&[0u8; 20]);
    assert!(matches!(decode_message(&buf), DecodeOutcome::Invalid));
}
