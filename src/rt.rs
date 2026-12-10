//! Minimal synchronous runtime primitives, replacing tokio's `mpsc` / `oneshot` / `Notify` / `duplex`.
//!
//! Everything is built on `std` `Mutex + Condvar`: no external deps, no thread pool, no reactor.
//! ADB connections follow a "one actor thread per device" model, where blocking is enough and async scheduling is unnecessary.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

// ==================== mpsc (bounded multi-producer, single-consumer) ====================

struct ChanState<T> {
    buf: VecDeque<T>,
    cap: usize,
    senders: usize,
    /// The receiver was dropped, so sending fails immediately.
    receiver_gone: bool,
}

struct Chan<T> {
    state: Mutex<ChanState<T>>,
    not_empty: Condvar,
    not_full: Condvar,
}

/// Sending half of a bounded channel (clonable).
pub struct Sender<T> {
    chan: Arc<Chan<T>>,
}

/// Receiving half of a bounded channel.
pub struct Receiver<T> {
    chan: Arc<Chan<T>>,
}

/// `send` failure: the receiver was dropped.
pub struct SendError<T>(pub T);

impl<T> std::fmt::Debug for SendError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SendError(..)")
    }
}
impl<T> std::fmt::Display for SendError<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("channel closed")
    }
}

/// Reason a `try_send` failed.
#[derive(Debug, PartialEq, Eq)]
pub enum TrySendError<T> {
    Full(T),
    Closed(T),
}

/// Result of a timed `recv`.
pub enum RecvTimeout<T> {
    Data(T),
    /// All senders were dropped and the buffer is empty.
    Closed,
    /// Timed out with no data available.
    Timeout,
}

/// `mpsc` namespace matching tokio's names, easing migration.
#[allow(unused_imports)]
pub mod mpsc {
    pub use super::{
        Receiver, RecvTimeout, SendError, Sender, TryRecvError, TrySendError, channel,
    };
}

/// Create a bounded channel (capacity is at least 1).
pub fn channel<T>(cap: usize) -> (Sender<T>, Receiver<T>) {
    let chan = Arc::new(Chan {
        state: Mutex::new(ChanState {
            buf: VecDeque::with_capacity(cap.min(1024)),
            cap: cap.max(1),
            senders: 1,
            receiver_gone: false,
        }),
        not_empty: Condvar::new(),
        not_full: Condvar::new(),
    });
    (Sender { chan: chan.clone() }, Receiver { chan })
}

impl<T> Sender<T> {
    /// Blocking send; waits when the channel is full.
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let mut st = self.chan.state.lock().unwrap();
        while st.buf.len() >= st.cap && !st.receiver_gone {
            st = self.chan.not_full.wait(st).unwrap();
        }
        if st.receiver_gone {
            return Err(SendError(value));
        }
        st.buf.push_back(value);
        self.chan.not_empty.notify_one();
        Ok(())
    }

    /// Same as [`Sender::send`] (tokio naming kept for migration).
    pub fn blocking_send(&self, value: T) -> Result<(), SendError<T>> {
        self.send(value)
    }

    /// Non-blocking send.
    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        let mut st = self.chan.state.lock().unwrap();
        if st.receiver_gone {
            return Err(TrySendError::Closed(value));
        }
        if st.buf.len() >= st.cap {
            return Err(TrySendError::Full(value));
        }
        st.buf.push_back(value);
        self.chan.not_empty.notify_one();
        Ok(())
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.chan.state.lock().unwrap().senders += 1;
        Sender {
            chan: self.chan.clone(),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut st = self.chan.state.lock().unwrap();
        st.senders -= 1;
        if st.senders == 0 {
            // Wake all waiters: they return None once senders == 0 and the buffer is empty.
            self.chan.not_empty.notify_all();
        }
    }
}

impl<T> Receiver<T> {
    /// Blocking receive; `None` when the channel is closed and drained.
    pub fn recv(&self) -> Option<T> {
        let mut st = self.chan.state.lock().unwrap();
        loop {
            if let Some(v) = st.buf.pop_front() {
                self.chan.not_full.notify_one();
                return Some(v);
            }
            if st.senders == 0 {
                return None;
            }
            st = self.chan.not_empty.wait(st).unwrap();
        }
    }

    /// Same as [`Receiver::recv`] (tokio naming kept for migration).
    pub fn blocking_recv(&self) -> Option<T> {
        self.recv()
    }

    /// Receive with a timeout.
    pub fn recv_timeout(&self, timeout: Duration) -> RecvTimeout<T> {
        let deadline = std::time::Instant::now() + timeout;
        let mut st = self.chan.state.lock().unwrap();
        loop {
            if let Some(v) = st.buf.pop_front() {
                self.chan.not_full.notify_one();
                return RecvTimeout::Data(v);
            }
            if st.senders == 0 {
                return RecvTimeout::Closed;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return RecvTimeout::Timeout;
            }
            let (guard, _) = self
                .chan
                .not_empty
                .wait_timeout(st, deadline - now)
                .unwrap();
            st = guard;
        }
    }

    /// Non-blocking receive.
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let mut st = self.chan.state.lock().unwrap();
        if let Some(v) = st.buf.pop_front() {
            self.chan.not_full.notify_one();
            return Ok(v);
        }
        if st.senders == 0 {
            return Err(TryRecvError::Disconnected);
        }
        Err(TryRecvError::Empty)
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        let mut st = self.chan.state.lock().unwrap();
        st.receiver_gone = true;
        self.chan.not_full.notify_all();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum TryRecvError {
    Empty,
    Disconnected,
}

// ==================== oneshot ====================

struct OneState<T> {
    value: Option<T>,
    done: bool,
}

/// One-shot sender.
pub struct OneSender<T> {
    shared: Arc<(Mutex<OneState<T>>, Condvar)>,
}

/// One-shot receiver.
pub struct OneReceiver<T> {
    shared: Arc<(Mutex<OneState<T>>, Condvar)>,
}

impl<T> std::fmt::Debug for OneSender<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OneSender(..)")
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct RecvError;

impl std::fmt::Display for RecvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("oneshot sender dropped without sending")
    }
}

impl<T> OneSender<T> {
    pub fn send(self, value: T) -> Result<(), T> {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if st.done {
            return Err(value);
        }
        st.value = Some(value);
        st.done = true;
        cv.notify_all();
        Ok(())
    }
}

impl<T> Drop for OneSender<T> {
    fn drop(&mut self) {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        if !st.done {
            st.done = true;
            cv.notify_all();
        }
    }
}

impl<T> OneReceiver<T> {
    /// Blocking wait; `Err(RecvError)` if the sender is dropped without sending.
    pub fn recv(self) -> Result<T, RecvError> {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        while !st.done {
            st = cv.wait(st).unwrap();
        }
        st.value.take().ok_or(RecvError)
    }
}

/// `oneshot` namespace matching tokio's names, easing migration.
#[allow(unused_imports)]
pub mod oneshot {
    pub use super::oneshot as channel;
    pub use super::{OneReceiver as Receiver, OneSender as Sender, RecvError};
}

pub fn oneshot<T>() -> (OneSender<T>, OneReceiver<T>) {
    let shared = Arc::new((
        Mutex::new(OneState {
            value: None,
            done: false,
        }),
        Condvar::new(),
    ));
    (
        OneSender {
            shared: shared.clone(),
        },
        OneReceiver { shared },
    )
}

// ==================== Notify ====================

struct NotifyState {
    /// An unconsumed `notify_one` permit.
    permits: usize,
    /// Generation counter for `notify_waiters`.
    generation: u64,
    /// Whether a notification was ever seen (for poll-style exit checks).
    signalled: bool,
}

/// Lightweight notification primitive: `notify_*` wakes `wait`.
pub struct Notify {
    state: Mutex<NotifyState>,
    cv: Condvar,
}

impl Default for Notify {
    fn default() -> Self {
        Self::new()
    }
}

impl Notify {
    pub fn new() -> Self {
        Notify {
            state: Mutex::new(NotifyState {
                permits: 0,
                generation: 0,
                signalled: false,
            }),
            cv: Condvar::new(),
        }
    }

    /// Wake one waiter (keeps a permit when nobody waits; a later `wait` returns immediately).
    pub fn notify_one(&self) {
        let mut st = self.state.lock().unwrap();
        st.permits += 1;
        st.signalled = true;
        self.cv.notify_all();
    }

    /// Wake all current waiters.
    pub fn notify_waiters(&self) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        st.signalled = true;
        self.cv.notify_all();
    }

    /// Whether a notification has been received (for poll-style exit checks).
    pub fn is_set(&self) -> bool {
        self.state.lock().unwrap().signalled
    }

    /// Wait once with a timeout; returns whether it arrived in time.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut st = self.state.lock().unwrap();
        if st.permits > 0 {
            st.permits -= 1;
            return true;
        }
        let generation = st.generation;
        loop {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, _) = self.cv.wait_timeout(st, deadline - now).unwrap();
            st = guard;
            if st.permits > 0 {
                st.permits -= 1;
                return true;
            }
            if st.generation != generation {
                return true;
            }
        }
    }

    /// Block for one notification (consume a permit or wait for a generation change).
    pub fn wait(&self) {
        let mut st = self.state.lock().unwrap();
        if st.permits > 0 {
            st.permits -= 1;
            return;
        }
        let generation = st.generation;
        while st.generation == generation {
            st = self.cv.wait(st).unwrap();
        }
    }
}

// ==================== duplex (bidirectional in-memory pipe) ====================

struct PipeState {
    buf: VecDeque<u8>,
    cap: usize,
    /// Write half closed: the reader sees EOF once the buffer drains.
    closed_write: bool,
    /// Read half closed: writes return BrokenPipe.
    closed_read: bool,
}

struct Pipe {
    state: Mutex<PipeState>,
    readable: Condvar,
    writable: Condvar,
}

impl Pipe {
    fn new(cap: usize) -> Self {
        Pipe {
            state: Mutex::new(PipeState {
                buf: VecDeque::with_capacity(cap.min(4096)),
                cap: cap.max(1),
                closed_write: false,
                closed_read: false,
            }),
            readable: Condvar::new(),
            writable: Condvar::new(),
        }
    }
}

/// One end of a bidirectional in-memory pipe; implements `Read + Write`.
pub struct PipeEnd {
    rx: Arc<Pipe>,
    tx: Arc<Pipe>,
}

pub fn duplex(cap: usize) -> (PipeEnd, PipeEnd) {
    let a2b = Arc::new(Pipe::new(cap));
    let b2a = Arc::new(Pipe::new(cap));
    (
        PipeEnd {
            rx: a2b.clone(),
            tx: b2a.clone(),
        },
        PipeEnd { rx: b2a, tx: a2b },
    )
}

impl Read for PipeEnd {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let mut st = self.rx.state.lock().unwrap();
        loop {
            if !st.buf.is_empty() {
                let n = out.len().min(st.buf.len());
                for slot in out.iter_mut().take(n) {
                    *slot = st.buf.pop_front().unwrap();
                }
                self.rx.writable.notify_all();
                return Ok(n);
            }
            if st.closed_write {
                return Ok(0);
            }
            st = self.rx.readable.wait(st).unwrap();
        }
    }
}

impl Write for PipeEnd {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        let mut st = self.tx.state.lock().unwrap();
        let mut written = 0usize;
        while written < data.len() {
            if st.closed_read {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "pipe reader closed",
                ));
            }
            if st.buf.len() < st.cap {
                let room = st.cap - st.buf.len();
                let n = room.min(data.len() - written);
                st.buf.extend(&data[written..written + n]);
                written += n;
                self.tx.readable.notify_all();
            } else {
                st = self.tx.writable.wait(st).unwrap();
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeEnd {
    fn drop(&mut self) {
        // Close this side's read and write halves and wake the peer.
        {
            let mut st = self.tx.state.lock().unwrap();
            st.closed_write = true;
            self.tx.readable.notify_all();
        }
        {
            let mut st = self.rx.state.lock().unwrap();
            st.closed_read = true;
            self.rx.writable.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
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
}
