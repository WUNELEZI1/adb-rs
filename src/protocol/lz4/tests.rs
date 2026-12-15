use super::*;

fn roundtrip(data: &[u8]) {
    let mut enc = FrameEncoder::new();
    let mut wire = Vec::new();
    wire.extend_from_slice(enc.header());
    enc.push(data, &mut wire);
    enc.finish(&mut wire);

    let mut dec = FrameDecoder::new();
    let mut got = Vec::new();
    dec.push(&wire, &mut got).unwrap();
    assert!(dec.is_finished(), "frame end mark missing");
    assert_eq!(got, data, "roundtrip mismatch (len {})", data.len());
}

#[test]
fn empty_payload() {
    roundtrip(b"");
}

#[test]
fn tiny_payload() {
    roundtrip(b"hello");
}

#[test]
fn repetitive_payload_compresses() {
    let data = vec![b'a'; 200 * 1024];
    let mut enc = FrameEncoder::new();
    let mut wire = Vec::new();
    enc.push(&data, &mut wire);
    enc.finish(&mut wire);
    assert!(wire.len() < data.len() / 10, "LZ4 should shrink runs");
    roundtrip(&data);
}

#[test]
fn block_boundaries() {
    for len in [
        BLOCK_SIZE - 1,
        BLOCK_SIZE,
        BLOCK_SIZE + 1,
        BLOCK_SIZE * 2,
        BLOCK_SIZE * 2 + 7,
    ] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        roundtrip(&data);
    }
}

#[test]
fn random_payload() {
    let mut state = 0x1234_5678u32;
    let data: Vec<u8> = (0..(300 * 1024))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state & 0xFF) as u8
        })
        .collect();
    roundtrip(&data);
}

#[test]
fn decodes_linked_blocks() {
    // Frame with two blocks where the second one references data from the first:
    // block 1 = 8 bytes of 'A'; block 2 = one sequence, offset 8, match length 8,
    // so it must read from the previous block's tail.
    let mut wire = Vec::new();
    wire.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
    wire.push(0x40); // version 01, linked blocks (bit5 = 0)
    wire.push(0x40);
    wire.push(((xxh32(&[0x40, 0x40]) >> 8) & 0xFF) as u8);

    let first = compress_block(&[b'A'; 8]);
    wire.extend_from_slice(&(first.len() as u32).to_le_bytes());
    wire.extend_from_slice(&first);

    // token 0x04 -> no literals, match length 4 + 4 = 8, offset 8 (first block's tail)
    let second = [0x04u8, 0x08, 0x00];
    wire.extend_from_slice(&(second.len() as u32).to_le_bytes());
    wire.extend_from_slice(&second);
    wire.extend_from_slice(&0u32.to_le_bytes());

    let mut dec = FrameDecoder::new();
    let mut got = Vec::new();
    dec.push(&wire, &mut got).unwrap();
    assert_eq!(got, [b'A'; 16]);
}

#[test]
fn xxh32_known_vectors() {
    assert_eq!(xxh32(b""), 0x02CC_5D05);
    assert_eq!(xxh32(b"a"), 0x550D_7456);
    assert_eq!(xxh32(b"abc"), 0x32D1_53FF);
}

/// Interop hook, run manually:
///   cargo test --target x86_64-unknown-linux-gnu interop_export -- --ignored
/// then verify `/tmp/adbrs_lz4_frame.bin` with an independent LZ4 decoder.
#[test]
#[ignore]
fn interop_export() {
    let mut data = Vec::new();
    for i in 0..200_000u32 {
        data.push((i % 251) as u8);
    }
    data.extend_from_slice(&vec![b'Z'; 150_000]);
    let mut state = 0xDEAD_BEEFu32;
    for _ in 0..150_000 {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        data.push((state & 0xFF) as u8);
    }

    let mut enc = FrameEncoder::new();
    let mut wire = Vec::new();
    wire.extend_from_slice(enc.header());
    enc.push(&data, &mut wire);
    enc.finish(&mut wire);
    std::fs::write("/tmp/adbrs_lz4_frame.bin", &wire).unwrap();
    std::fs::write("/tmp/adbrs_lz4_plain.bin", &data).unwrap();
}

/// Decode a frame produced by an independent encoder (see the Python check).
#[test]
#[ignore]
fn interop_import() {
    let wire = std::fs::read("/tmp/adbrs_lz4_py.lz4").unwrap();
    let plain = std::fs::read("/tmp/adbrs_lz4_plain.bin").unwrap();
    let mut dec = FrameDecoder::new();
    let mut got = Vec::new();
    dec.push(&wire, &mut got).unwrap();
    assert!(dec.is_finished());
    assert_eq!(got, plain);
}
/// Throughput probe: `cargo test --release bench_throughput -- --ignored --nocapture`
#[test]
#[ignore]
fn bench_throughput() {
    use std::time::Instant;

    let mut data = Vec::with_capacity(16 << 20);
    let mut state = 0x1234_5678u32;
    while data.len() < (16 << 20) {
        // Mix of compressible runs and pseudo-random bytes, closer to real payloads.
        data.extend_from_slice(&vec![b'K'; 96 * 1024]);
        for _ in 0..(32 * 1024) {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            data.push((state & 0xFF) as u8);
        }
    }
    let mb = data.len() as f64 / (1024.0 * 1024.0);

    let t = Instant::now();
    let mut enc = FrameEncoder::new();
    let mut wire = Vec::new();
    wire.extend_from_slice(enc.header());
    enc.push(&data, &mut wire);
    enc.finish(&mut wire);
    let ct = t.elapsed();

    let t = Instant::now();
    let mut dec = FrameDecoder::new();
    let mut out = Vec::new();
    dec.push(&wire, &mut out).unwrap();
    let dt = t.elapsed();

    assert_eq!(out, data);
    println!(
        "compress   {:>6.1} MB/s | decompress {:>6.1} MB/s | ratio {:.2}x | {:.1} MiB -> {:.1} MiB",
        mb / ct.as_secs_f64(),
        mb / dt.as_secs_f64(),
        data.len() as f64 / wire.len() as f64,
        mb,
        wire.len() as f64 / (1024.0 * 1024.0)
    );
}
/// A tiny block that claims a gigantic match must be rejected, not expanded.
#[test]
fn decompression_bomb_is_rejected() {
    let mut wire = Vec::new();
    wire.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
    wire.push(0x60);
    wire.push(0x40);
    wire.push(((xxh32(&[0x60, 0x40]) >> 8) & 0xFF) as u8);

    // token 0x1F: one literal, match length 15 (extended), offset 1.
    let mut block = vec![0x1Fu8, b'A', 0x01, 0x00];
    block.extend(std::iter::repeat_n(0xFF, 4000));
    wire.extend_from_slice(&(block.len() as u32).to_le_bytes());
    wire.extend_from_slice(&block);

    let mut dec = FrameDecoder::new();
    let mut out = Vec::new();
    assert!(dec.push(&wire, &mut out).is_err(), "bomb must be rejected");
    assert!(
        out.len() <= BLOCK_SIZE,
        "no over-allocation before rejection"
    );
}

/// Arbitrary block bodies behind a valid header must never panic.
#[test]
fn hostile_bodies_do_not_panic() {
    let mut state = 0x1357_9BDFu32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    for _ in 0..400 {
        let mut wire = Vec::new();
        wire.extend_from_slice(&FRAME_MAGIC.to_le_bytes());
        wire.push(0x60);
        wire.push(0x40);
        wire.push(((xxh32(&[0x60, 0x40]) >> 8) & 0xFF) as u8);
        let len = (next() % 128) as usize;
        wire.extend_from_slice(&(len as u32).to_le_bytes());
        for _ in 0..len {
            wire.push((next() & 0xFF) as u8);
        }
        let mut dec = FrameDecoder::new();
        let mut out = Vec::new();
        let _ = dec.push(&wire, &mut out);
    }
}
