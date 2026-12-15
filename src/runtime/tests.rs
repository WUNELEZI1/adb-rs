use super::*;
use std::thread;

#[test]
fn mpsc_preserves_order_and_closes() {
    let (tx, rx) = channel::<u32>(4);
    let t = thread::spawn(move || {
        for i in 0..100 {
            tx.send(i).unwrap();
        }
    });
    for i in 0..100 {
        assert_eq!(rx.recv(), Some(i));
    }
    assert_eq!(rx.recv(), None);
    t.join().unwrap();
}

#[test]
fn mpsc_timeout_and_try_send() {
    let (tx, rx) = channel::<u8>(1);
    tx.send(1).unwrap();
    assert!(matches!(tx.try_send(2), Err(TrySendError::Full(2))));
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(50)),
        RecvTimeout::Data(1)
    ));
    assert!(matches!(
        rx.recv_timeout(Duration::from_millis(20)),
        RecvTimeout::Timeout
    ));
}

#[test]
fn oneshot_delivers_and_detects_drop() {
    let (tx, rx) = oneshot::<u8>();
    tx.send(7).unwrap();
    assert_eq!(rx.recv().unwrap(), 7);

    let (tx, rx) = oneshot::<u8>();
    drop(tx);
    assert!(rx.recv().is_err());
}

#[test]
fn notify_latches_permit() {
    let n = Notify::new();
    n.notify_one(); // no waiters: the permit is kept
    n.wait(); // returns immediately, must not block
}

#[test]
fn duplex_transfers_bidirectionally() {
    let (mut a, mut b) = duplex(64);
    a.write_all(b"ping").unwrap();
    let mut buf = [0u8; 4];
    b.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"ping");

    b.write_all(b"pong").unwrap();
    a.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"pong");

    drop(a);
    assert_eq!(b.read(&mut buf).unwrap(), 0); // EOF
}
