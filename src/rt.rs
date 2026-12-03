//! 极简同步运行时原语，替代 `tokio` 的 `mpsc` / `oneshot` / `Notify` / `duplex`。
//!
//! 全部基于 `std` 的 `Mutex + Condvar`，无外部依赖、无线程池、无 reactor：
//! adb 的连接是"一设备一 actor 线程"的模型，同步阻塞即可，不需要异步调度。

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

// ==================== mpsc（有界多生产者单消费者） ====================

struct ChanState<T> {
    buf: VecDeque<T>,
    cap: usize,
    senders: usize,
    /// 接收端已释放：发送立即失败。
    receiver_gone: bool,
}

struct Chan<T> {
    state: Mutex<ChanState<T>>,
    not_empty: Condvar,
    not_full: Condvar,
}

/// 有界通道的发送端（可克隆）。
pub struct Sender<T> {
    chan: Arc<Chan<T>>,
}

/// 有界通道的接收端。
pub struct Receiver<T> {
    chan: Arc<Chan<T>>,
}

/// `send` 失败：接收端已释放。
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

/// `try_send` 失败原因。
#[derive(Debug, PartialEq, Eq)]
pub enum TrySendError<T> {
    Full(T),
    Closed(T),
}

/// `recv` 超时结果。
pub enum RecvTimeout<T> {
    Data(T),
    /// 所有发送端已释放且缓冲区为空。
    Closed,
    /// 超时，暂无数据。
    Timeout,
}

/// 与 tokio 同名的 `mpsc` 命名空间，便于迁移。
#[allow(unused_imports)]
pub mod mpsc {
    pub use super::{
        Receiver, RecvTimeout, SendError, Sender, TryRecvError, TrySendError, channel,
    };
}

/// 创建有界通道（容量至少 1）。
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
    /// 阻塞发送；若通道已满则等待消费者取走数据。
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

    /// 与 [`Sender::send`] 相同（保留 tokio 命名以便迁移）。
    pub fn blocking_send(&self, value: T) -> Result<(), SendError<T>> {
        self.send(value)
    }

    /// 非阻塞发送。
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
            // 唤醒所有等待者：它们会在看到 senders == 0 且缓冲为空后返回 None。
            self.chan.not_empty.notify_all();
        }
    }
}

impl<T> Receiver<T> {
    /// 阻塞接收；通道关闭且无剩余数据时返回 `None`。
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

    /// 与 [`Receiver::recv`] 相同（保留 tokio 命名以便迁移）。
    pub fn blocking_recv(&self) -> Option<T> {
        self.recv()
    }

    /// 带超时接收。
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

    /// 非阻塞接收。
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

/// 一次性发送端。
pub struct OneSender<T> {
    shared: Arc<(Mutex<OneState<T>>, Condvar)>,
}

/// 一次性接收端。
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
    /// 阻塞等待；发送端已释放且未发送时返回 `Err(RecvError)`。
    pub fn recv(self) -> Result<T, RecvError> {
        let (lock, cv) = &*self.shared;
        let mut st = lock.lock().unwrap();
        while !st.done {
            st = cv.wait(st).unwrap();
        }
        st.value.take().ok_or(RecvError)
    }
}

/// 与 tokio 同名的 `oneshot` 命名空间，便于迁移。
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
    /// 尚未被消费的 `notify_one` 许可。
    permits: usize,
    /// `notify_waiters` 的代际计数。
    generation: u64,
    /// 是否曾被通知（供轮询式退出检查）。
    signalled: bool,
}

/// 轻量通知原语：`notify_*` 唤醒 `wait`。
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

    /// 唤醒一个等待者（无等待者时保留许可，后续 `wait` 立即返回）。
    pub fn notify_one(&self) {
        let mut st = self.state.lock().unwrap();
        st.permits += 1;
        st.signalled = true;
        self.cv.notify_all();
    }

    /// 唤醒当前所有等待者。
    pub fn notify_waiters(&self) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        st.signalled = true;
        self.cv.notify_all();
    }

    /// 是否已经收到过通知（用于轮询式退出检查）。
    pub fn is_set(&self) -> bool {
        self.state.lock().unwrap().signalled
    }

    /// 带超时等待一次通知；返回是否在超时前收到。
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

    /// 阻塞等待一次通知（消费一个许可，或等到代际变化）。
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

// ==================== duplex（双向内存管道） ====================

struct PipeState {
    buf: VecDeque<u8>,
    cap: usize,
    /// 写端已关闭：读端读到空缓冲后返回 EOF。
    closed_write: bool,
    /// 读端已关闭：写端返回 BrokenPipe。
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

/// 双向内存管道的一端；实现 `Read + Write`。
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
        // 关闭自己这一侧的写端与读端，唤醒对端。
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
        n.notify_one(); // 无等待者：保留许可
        n.wait(); // 立即返回，不应阻塞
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
