//! ADB *transport* protocol implementation (the CNXN/AUTH/OPEN/WRTE/OKAY/CLSE
//! multiplexed stream protocol spoken with an `adbd` over USB or TCP).
//!
//! The transport is byte-agnostic: a pair of channels (`raw_rx` / `raw_tx`)
//! carries the undecoded byte stream to/from the device. A background *actor*
//! task ([`actor`]) parses the 24-byte framed messages, performs the CNXN/AUTH
//! handshake, and multiplexes independent logical streams identified by a
//! local id.

pub mod usb_transport;

mod actor;
mod bridge;
mod message;
mod stream;

#[allow(unused_imports)]
pub use message::{
    A_AUTH, A_CLSE, A_CNXN, A_OKAY, A_OPEN, A_STLS, A_STLS_VERSION, A_SYNC, A_VERSION_MIN,
    A_VERSION_SKIP_CHECKSUM, A_WRTE, ADB_AUTH_RSAPUBLICKEY, ADB_AUTH_SIGNATURE, ADB_AUTH_TOKEN,
    ADB_MAX_DATA_TCP, ADB_MAX_DATA_USB, ADB_VERSION, AdbMessage, DecodeOutcome, decode_message,
    decode_message_ex,
};
#[allow(unused_imports)]
pub use stream::{DeviceConnection, DeviceInfo, StreamHandle, StreamReader, StreamWriter, TryRead};

use crate::auth::AuthKey;
use crate::error::Result;
use crate::runtime::{Notify, mpsc};
use std::sync::{Arc, Mutex};

use actor::{Actor, Event};
use stream::ActorCmd;

pub fn spawn_connection(
    raw_rx: mpsc::Receiver<Vec<u8>>,
    raw_tx: mpsc::Sender<Vec<u8>>,
    max_data: u32,
    auth: Arc<AuthKey>,
) -> Result<DeviceConnection> {
    spawn_connection_inner(raw_rx, raw_tx, max_data, auth, false)
}

/// Like [`spawn_connection`], but the caller already sent the host CNXN (used by
/// the TCP transport so it can intercept `A_STLS` before the actor starts).
pub(crate) fn spawn_connection_after_cnxn(
    raw_rx: mpsc::Receiver<Vec<u8>>,
    raw_tx: mpsc::Sender<Vec<u8>>,
    max_data: u32,
    auth: Arc<AuthKey>,
) -> Result<DeviceConnection> {
    spawn_connection_inner(raw_rx, raw_tx, max_data, auth, true)
}

fn spawn_connection_inner(
    raw_rx: mpsc::Receiver<Vec<u8>>,
    raw_tx: mpsc::Sender<Vec<u8>>,
    max_data: u32,
    auth: Arc<AuthKey>,
    initial_cnxn_sent: bool,
) -> Result<DeviceConnection> {
    let (cmd_tx, cmd_rx) = mpsc::channel::<ActorCmd>(64);
    let (out_tx, out_rx) = mpsc::channel::<(u32, Vec<u8>)>(256);
    let (ev_tx, ev_rx) = mpsc::channel::<Event>(256);
    let ready = Arc::new(Notify::new());

    // Three inputs merge into one event channel; the actor reads a single channel (replacing select!).
    {
        let e = ev_tx.clone();
        std::thread::spawn(move || {
            while let Some(b) = raw_rx.recv() {
                if e.send(Event::Raw(Some(b))).is_err() {
                    return;
                }
            }
            let _ = e.send(Event::Raw(None));
        });
    }
    {
        let e = ev_tx.clone();
        std::thread::spawn(move || {
            while let Some(c) = cmd_rx.recv() {
                if e.send(Event::Cmd(Some(c))).is_err() {
                    return;
                }
            }
            let _ = e.send(Event::Cmd(None));
        });
    }
    {
        let e = ev_tx.clone();
        std::thread::spawn(move || {
            while let Some(o) = out_rx.recv() {
                if e.send(Event::Out(Some(o))).is_err() {
                    return;
                }
            }
            let _ = e.send(Event::Out(None));
        });
    }
    drop(ev_tx);

    let info = Arc::new(Mutex::new(DeviceInfo::default()));
    let actor = Actor::new(
        ev_rx,
        raw_tx,
        out_tx.clone(),
        cmd_tx.clone(),
        max_data,
        auth,
        ready.clone(),
        info.clone(),
        initial_cnxn_sent,
    );
    std::thread::spawn(move || {
        actor.run();
    });
    Ok(DeviceConnection::new(cmd_tx, ready, info))
}

#[cfg(test)]
mod tests;
