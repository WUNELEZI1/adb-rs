//! Logical stream handles and the device-connection handle exposed to callers.
//! The framing actor itself lives in [`super::actor`].

use crate::error::{Context, Result};
use crate::runtime::{Notify, mpsc, oneshot};
use std::sync::{Arc, Mutex};

pub(super) enum ActorCmd {
    Open {
        service: String,
        reply: oneshot::Sender<Result<StreamHandle>>,
    },
    CloseStream {
        local_id: u32,
    },
    /// Liveness probe: the actor treats it as a no-op. If the actor is already
    /// dead its `cmd_rx` is dropped and `send` fails, which callers use to
    /// detect a dead connection.
    Ping,
    Shutdown,
}

pub(super) fn parse_device_info(banner: &[u8]) -> DeviceInfo {
    let text = String::from_utf8_lossy(banner);
    let body = text.split_once("::").map(|(_, b)| b).unwrap_or("");
    let mut info = DeviceInfo::default();
    for part in body.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        match k {
            "ro.product.name" => info.product = v.to_string(),
            "ro.product.model" => info.model = v.to_string(),
            "ro.product.device" => info.device = v.to_string(),
            "features" => {
                info.features = v
                    .split(',')
                    .filter(|x| !x.is_empty())
                    .map(|x| x.to_string())
                    .collect()
            }
            _ => {}
        }
    }
    info
}

/// Identity the device reports in its CNXN banner (`device::ro.product.name=...;...`).
#[derive(Clone, Debug, Default)]
pub struct DeviceInfo {
    pub product: String,
    pub model: String,
    pub device: String,
    /// The `features=` list from the device CNXN banner (e.g. `shell_v2`, `sendrecv_v2`).
    pub features: Vec<String>,
}

/// Handle to a device connection, held by the device manager.
#[derive(Clone)]
pub struct DeviceConnection {
    cmd_tx: mpsc::Sender<ActorCmd>,
    ready: Arc<Notify>,
    /// Filled from the CNXN banner after handshake; used by `devices -l`.
    info: Arc<Mutex<DeviceInfo>>,
}

impl DeviceConnection {
    pub(super) fn new(
        cmd_tx: mpsc::Sender<ActorCmd>,
        ready: Arc<Notify>,
        info: Arc<Mutex<DeviceInfo>>,
    ) -> Self {
        Self {
            cmd_tx,
            ready,
            info,
        }
    }

    /// Wait until the CNXN/AUTH handshake has completed (or failed).
    pub fn wait_ready(&self) {
        self.ready.wait();
    }

    /// Wait for the handshake with a timeout; returns whether it became ready in time.
    pub fn wait_ready_timeout(&self, timeout: std::time::Duration) -> bool {
        self.ready.wait_timeout(timeout)
    }

    /// Device identity (product/model/device from the CNXN banner); unknown fields are empty.
    pub fn info(&self) -> DeviceInfo {
        self.info.lock().unwrap().clone()
    }

    /// Open a logical stream to `service` (e.g. `shell:ls`, `sync:`, `exec:...`).
    pub fn open_stream(&self, service: &str) -> Result<StreamHandle> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ActorCmd::Open {
                service: service.to_string(),
                reply: reply_tx,
            })
            .context("device actor is down")?;
        reply_rx
            .recv()
            .context("device actor is down")?
            .context("open stream")
    }

    /// Request the actor to shut down.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.send(ActorCmd::Shutdown);
    }

    /// Returns `true` if the device actor task is still alive.
    pub fn ping(&self) -> bool {
        self.cmd_tx.send(ActorCmd::Ping).is_ok()
    }
}

/// A bidirectional logical stream to a device service.
pub struct StreamHandle {
    local_id: u32,
    out_tx: mpsc::Sender<(u32, Vec<u8>)>,
    in_rx: mpsc::Receiver<Option<Vec<u8>>>,
    cmd_tx: mpsc::Sender<ActorCmd>,
}

impl StreamHandle {
    pub(super) fn new(
        local_id: u32,
        out_tx: mpsc::Sender<(u32, Vec<u8>)>,
        in_rx: mpsc::Receiver<Option<Vec<u8>>>,
        cmd_tx: mpsc::Sender<ActorCmd>,
    ) -> Self {
        Self {
            local_id,
            out_tx,
            in_rx,
            cmd_tx,
        }
    }

    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.out_tx
            .send((self.local_id, data.to_vec()))
            .context("device stream closed")?;
        Ok(())
    }

    /// Receive the next chunk of data, or `None` when the device closed the stream.
    pub fn read(&mut self) -> Option<Vec<u8>> {
        self.in_rx.recv().flatten()
    }

    pub fn close(&self) {
        let _ = self.cmd_tx.send(ActorCmd::CloseStream {
            local_id: self.local_id,
        });
    }

    /// Split into a clonable writer and an owned reader (for concurrent proxying).
    ///
    /// `StreamHandle` implements `Drop`, so its fields cannot be moved out
    /// directly. We wrap `self` in `ManuallyDrop` to skip the destructor and
    /// read the channel endpoints out via `ptr::read`.
    pub fn split(self) -> (StreamWriter, StreamReader) {
        use std::mem::ManuallyDrop;
        let this = ManuallyDrop::new(self);
        let writer = StreamWriter {
            local_id: this.local_id,
            out_tx: unsafe { std::ptr::read(&this.out_tx) },
            cmd_tx: unsafe { std::ptr::read(&this.cmd_tx) },
        };
        let reader = StreamReader {
            in_rx: unsafe { std::ptr::read(&this.in_rx) },
        };
        (writer, reader)
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        let _ = self.cmd_tx.try_send(ActorCmd::CloseStream {
            local_id: self.local_id,
        });
    }
}

/// Writing half of a [`StreamHandle`] (cheaply clonable).
#[derive(Clone)]
pub struct StreamWriter {
    local_id: u32,
    out_tx: mpsc::Sender<(u32, Vec<u8>)>,
    cmd_tx: mpsc::Sender<ActorCmd>,
}

impl StreamWriter {
    pub fn write(&self, data: &[u8]) -> Result<()> {
        self.out_tx
            .send((self.local_id, data.to_vec()))
            .context("device stream closed")?;
        Ok(())
    }

    pub fn close(&self) {
        let _ = self.cmd_tx.send(ActorCmd::CloseStream {
            local_id: self.local_id,
        });
    }
}

/// Three-state result of a non-blocking read, so "end of stream" and "no data yet" stay distinct.
#[derive(Debug)]
pub enum TryRead {
    /// A chunk of data was read.
    Data(Vec<u8>),
    /// End of stream (peer closed); the consumer should stop and send FIN.
    End,
    /// The channel has no data right now; retry later.
    WouldBlock,
}

/// Reading half of a [`StreamHandle`].
pub struct StreamReader {
    pub(super) in_rx: mpsc::Receiver<Option<Vec<u8>>>,
}

impl StreamReader {
    pub fn read(&mut self) -> Option<Vec<u8>> {
        self.in_rx.recv().flatten()
    }

    /// Non-blocking read returning three states, used by the server proxy to batch chunks.
    ///
    /// The end-of-stream signal must be distinguished from "no data": consuming `Some(None)`
    /// as if it were empty would block the outer loop forever (hanging pull/shell).
    pub fn try_read(&mut self) -> TryRead {
        match self.in_rx.try_recv() {
            Ok(Some(data)) => TryRead::Data(data),
            Ok(None) => TryRead::End,
            Err(mpsc::TryRecvError::Empty) => TryRead::WouldBlock,
            Err(mpsc::TryRecvError::Disconnected) => TryRead::End,
        }
    }
}
