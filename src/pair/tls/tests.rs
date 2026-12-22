use super::*;

#[test]
fn nonce_xors_sequence_into_last_eight_bytes() {
    let iv = [0x11u8; 12];
    let n0 = make_nonce(&iv, 0);
    assert_eq!(n0, iv);
    let n1 = make_nonce(&iv, 1);
    assert_eq!(&n1[4..], &[0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x10]);
}

#[test]
fn expand_label_matches_rfc8448_vectors_shape() {
    // Only length and determinism are checked; correctness is proven by the end-to-end handshake.
    let secret = [7u8; 32];
    let a = expand_label(&secret, "key", &[], 16);
    let b = expand_label(&secret, "key", &[], 16);
    assert_eq!(a, b);
    assert_eq!(a.len(), 16);
    assert_ne!(a, expand_label(&secret, "iv", &[], 16));
}

#[test]
fn key_schedule_matches_rfc8448() {
    // The first three steps of RFC 8448 "Simple 1-RTT Handshake" precisely validate the HKDF implementation.
    let early = hkdf_extract(&[], &[0u8; 32]);
    assert_eq!(
        hex(&early),
        "33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a"
    );
    let empty_hash = Sha256::digest([]);
    let derived = expand_label(&early, "derived", &empty_hash, 32);
    assert_eq!(
        hex(&derived),
        "6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba"
    );
    let ecdhe = (0..32)
        .map(|i| {
            u8::from_str_radix(
                &"8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d"
                    [i * 2..i * 2 + 2],
                16,
            )
            .unwrap()
        })
        .collect::<Vec<u8>>();
    let hs = hkdf_extract(&derived, &ecdhe);
    assert_eq!(
        hex(&hs),
        "1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac"
    );
}

#[test]
fn exporter_matches_boringssl_two_layer_vector() {
    // Generated with the byte-level logic of BoringSSL `CRYPTO_tls13_hkdf_expand_label` (cross-checked
    // against ssl/tls13_enc.cc and crypto/fipsmodule/tls/kdf.cc.inc).
    // Key: the first-layer label must be "adb-label\0" (10 bytes incl. NUL), matching AOSP
    // SSL_export_keying_material(..., "adb-label", sizeof=10, ...).
    let es: [u8; 32] = (0..32u8).collect::<Vec<_>>().try_into().unwrap();
    let out = derive_exporter(&es, 64);
    assert_eq!(
        hex(&out),
        "a9eec854537abce7224ba7ac1e0edb2da159716433c843df09ae9c09bdb073e48\
         5ad61d89ec37f0e2a654b852b92aeeebb480345282e7ed5549d3146b04c5ebb"
    );
    // An empty label exports a completely different value -- the previous pairing failure; guard against regression.
    let empty_hash = Sha256::digest([]);
    let wrong = expand_label(
        &expand_label(&es, "", &empty_hash, 32),
        "exporter",
        &empty_hash,
        64,
    );
    assert_ne!(out, wrong);
}

#[test]
fn client_hello_has_expected_shape() {
    let ch = build_client_hello(&[1u8; 32], &[2u8; 32], &[3u8; 32]);
    assert_eq!(ch[0], HS_CLIENT_HELLO);
    let body_len = u32::from_be_bytes([0, ch[1], ch[2], ch[3]]) as usize;
    assert_eq!(body_len + 4, ch.len());
    // legacy_version must be 0x0303
    assert_eq!(&ch[4..6], &[0x03, 0x03]);
}

#[test]
fn transport_halves_roundtrip_large_payload_across_records() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = std::thread::spawn(move || listener.accept().unwrap().0);
    let client = TcpStream::connect(addr).unwrap();
    let server = accept.join().unwrap();

    let key = [7u8; 16];
    let iv = [9u8; 12];
    let mut writer = TlsWriteHalf {
        tcp: client,
        key,
        iv,
        seq: 0,
    };
    let mut reader = TlsReadHalf {
        tcp: server,
        key,
        iv,
        seq: 0,
        pending: Vec::new(),
    };

    let data: Vec<u8> = (0..40_000usize).map(|i| (i * 31 % 251) as u8).collect();
    let send = data.clone();
    let t = std::thread::spawn(move || {
        writer.write_all(&send).unwrap();
        writer.flush().unwrap();
    });
    let mut got = vec![0u8; data.len()];
    reader.read_exact(&mut got).unwrap();
    t.join().unwrap();
    assert_eq!(got, data);
}
