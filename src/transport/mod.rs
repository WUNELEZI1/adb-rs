//! ADB *transport* protocol implementation (the CNXN/AUTH/OPEN/WRTE/OKAY/CLSE
//! multiplexed stream protocol spoken with an `adbd` over USB or TCP).
//!
//! The transport is byte-agnostic: a pair of channels (`raw_rx` / `raw_tx`)
//! carries the undecoded byte stream to/from the device. A background *actor*
//! task parses the 24-byte framed messages, performs the CNXN/AUTH handshake,
//! and multiplexes independent logical streams identified by a local id.

pub mod usb_transport;

use crate::error::{Context, Result};
use crate::runtime::{Notify, RecvTimeout, mpsc, oneshot};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};

use crate::auth::AuthKey;

/// Earliest ADB protocol version: `data_check` is computed (byte sum) and verified by the receiver.
pub const A_VERSION_MIN: u32 = 0x0100_0000;
/// From this version on, `data_check` is neither computed nor verified (AOSP `A_VERSION_SKIP_CHECKSUM`).
///
/// Android 11 (API 30) adbd advertises it: in its CNXN/AUTH/OPEN frames
/// `data_check` holds an arbitrary value; official adb likewise writes anything and ignores the field.
/// Verifying it under the old rules would mark every valid frame as corrupt. Older releases (API 21/27)
/// still use `A_VERSION_MIN` with byte-sum verification, so the correct [`crate::utils::adb_checksum`] is required.
pub const A_VERSION_SKIP_CHECKSUM: u32 = 0x0100_0001;
/// Protocol version we advertise (matches current AOSP adb).
pub const ADB_VERSION: u32 = A_VERSION_SKIP_CHECKSUM;
/// Maximum payload size negotiated for TCP transports.
pub const ADB_MAX_DATA_TCP: u32 = 1024 * 1024;
/// Maximum payload size for USB transports.
///
/// Matches AOSP `MAX_PAYLOAD_USB` (256 KiB). Older adbd advertise their own
/// (smaller) value in the CNXN reply; we obey the negotiated minimum on
/// outbound writes and stream-parse inbound data, so a larger value is safe
/// and gives higher throughput on modern devices.
pub const ADB_MAX_DATA_USB: u32 = 256 * 1024;

// ADB transport command identifiers ("CNXN", "AUTH", ... as little-endian u32).
pub const A_SYNC: u32 = 0x434e_5953;
pub const A_CNXN: u32 = 0x4e58_4e43;
pub const A_AUTH: u32 = 0x4854_5541;
pub const A_OPEN: u32 = 0x4e45_504f;
pub const A_OKAY: u32 = 0x5941_4b4f;
pub const A_CLSE: u32 = 0x4553_4c43;
pub const A_WRTE: u32 = 0x4554_5257;

// AUTH sub-commands.
pub const ADB_AUTH_TOKEN: u32 = 1;
pub const ADB_AUTH_SIGNATURE: u32 = 2;
pub const ADB_AUTH_RSAPUBLICKEY: u32 = 3;

/// A single ADB transport message.
#[derive(Debug, Clone)]
pub struct AdbMessage {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data: Vec<u8>,
}

impl AdbMessage {
    pub fn new(command: u32, arg0: u32, arg1: u32, data: Vec<u8>) -> Self {
        Self {
            command,
            arg0,
            arg1,
            data,
        }
    }

    /// Serialize a message with its 24-byte little-endian header.
    pub fn encode(&self) -> Vec<u8> {
        Self::encode_parts(self.command, self.arg0, self.arg1, &self.data)
    }

    /// Serialize straight from a payload slice.
    ///
    /// The hot write path already owns its payload, so building an `AdbMessage`
    /// first would copy the whole chunk (up to `maxdata`, 64 KiB by default) a
    /// second time just to have something to serialize.
    pub fn encode_parts(command: u32, arg0: u32, arg1: u32, data: &[u8]) -> Vec<u8> {
        crate::trace!(
            "-> {} arg0={} arg1={} len={}",
            cmd_name(command),
            arg0,
            arg1,
            data.len()
        );
        let magic = command ^ 0xffff_ffff;
        let mut v = Vec::with_capacity(24 + data.len());
        v.extend_from_slice(&command.to_le_bytes());
        v.extend_from_slice(&arg0.to_le_bytes());
        v.extend_from_slice(&arg1.to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(&crate::utils::adb_checksum(data).to_le_bytes());
        v.extend_from_slice(&magic.to_le_bytes());
        v.extend_from_slice(data);
        v
    }
}

/// Human-readable name for a transport command (debug logging).
#[allow(dead_code)]
fn cmd_name(c: u32) -> &'static str {
    match c {
        A_SYNC => "A_SYNC",
        A_CNXN => "A_CNXN",
        A_AUTH => "A_AUTH",
        A_OPEN => "A_OPEN",
        A_OKAY => "A_OKAY",
        A_CLSE => "A_CLSE",
        A_WRTE => "A_WRTE",
        _ => "UNKNOWN",
    }
}

/// Outcome of attempting to decode one ADB message from a byte buffer.
pub enum DecodeOutcome {
    /// Not enough bytes for a full frame yet; wait for more.
    Incomplete,
    /// A frame was present but failed magic/CRC validation — the stream is
    /// desynchronised or corrupt and the connection must be torn down.
    Invalid,
    /// One message decoded successfully (`message`, `bytes_consumed`).
    Ok(AdbMessage, usize),
}

/// Try to decode one message from `buf`.
///
/// Beyond framing, this validates the two integrity fields the AOSP wire
/// protocol requires every recipient to check (`protocol.txt`: "Receipt of an
/// invalid message header, corrupt message payload ... MUST result in the
/// closing of the remote connection"):
///   * `magic` must equal `command ^ 0xffffffff` (otherwise we are not aligned
///     on a real frame boundary), and
///   * `data_check` must equal the AOSP checksum (byte sum) of the payload.
pub fn decode_message(buf: &[u8]) -> DecodeOutcome {
    decode_message_ex(buf, true)
}

/// Same as [`decode_message`], but can skip `data_crc32` verification based on the negotiated version.
///
/// `verify_crc` should be `peer version < [`A_VERSION_SKIP_CHECKSUM`]`:
/// the field is meaningless in newer protocols and verifying it would drop valid frames.
pub fn decode_message_ex(buf: &[u8], verify_checksum: bool) -> DecodeOutcome {
    if buf.len() < 24 {
        return DecodeOutcome::Incomplete;
    }
    let command = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let arg0 = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let arg1 = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    let data_len = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    let crc_stored = u32::from_le_bytes(buf[16..20].try_into().unwrap());
    let magic = u32::from_le_bytes(buf[20..24].try_into().unwrap());
    if magic != command ^ 0xffff_ffff {
        return DecodeOutcome::Invalid;
    }
    // Defensive bound: a frame whose declared data length is absurd can never
    // be completed (the bytes will never arrive), and would otherwise leave the
    // caller stuck in `Incomplete` forever — the actor's run loop has no recv
    // timeout, so a misaligned stream would silently wedge the connection.
    // Treat such a frame as corrupt/misaligned rather than waiting endlessly.
    const MAX_ADB_DATA: usize = 4 * 1024 * 1024;
    if data_len > MAX_ADB_DATA {
        return DecodeOutcome::Invalid;
    }
    let total = 24 + data_len;
    if buf.len() < total {
        return DecodeOutcome::Incomplete;
    }
    let data = buf[24..total].to_vec();
    if verify_checksum && crc_stored != crate::utils::adb_checksum(&data) {
        return DecodeOutcome::Invalid;
    }
    DecodeOutcome::Ok(
        AdbMessage {
            command,
            arg0,
            arg1,
            data,
        },
        total,
    )
}

// ---------------------------------------------------------------------------
// Actor
// ---------------------------------------------------------------------------

struct StreamState {
    in_tx: mpsc::Sender<Option<Vec<u8>>>,
    remote_id: u32,
    credit: u32,
    pending: VecDeque<Vec<u8>>,
}

enum ActorCmd {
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

/// Merged events: device bytes / control commands / stream writes.
///
/// All three sources (reader thread, command sender, stream writers) feed one channel,
/// so the actor just blocks on a single channel and no `select!` is needed.
enum Event {
    Raw(Option<Vec<u8>>),
    Cmd(Option<ActorCmd>),
    Out(Option<(u32, Vec<u8>)>),
}

/// Parse the device CNXN banner: `device::ro.product.name=X;ro.product.model=Y;...`
fn parse_device_info(banner: &[u8]) -> DeviceInfo {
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
    in_rx: mpsc::Receiver<Option<Vec<u8>>>,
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

struct Actor {
    events_rx: mpsc::Receiver<Event>,
    raw_tx: mpsc::Sender<Vec<u8>>,
    out_tx: mpsc::Sender<(u32, Vec<u8>)>,
    cmd_tx: mpsc::Sender<ActorCmd>,
    streams: HashMap<u32, StreamState>,
    next_id: u32,
    /// Max payload *we* are willing to accept (advertised in our CNXN).
    max_data: u32,
    /// Max payload the *device* is willing to accept, taken from the device's
    /// CNXN `arg1`. `0` until we learn it. The effective outbound cap is
    /// `min(max_data, peer_max_data)` per protocol.txt ("payload MUST be <=
    /// maxdata" — maxdata is the *recipient's* limit).
    peer_max_data: u32,
    auth: Arc<AuthKey>,
    inbuf: Vec<u8>,
    ready: Arc<Notify>,
    /// Device identity parsed from the CNXN banner (for devices -l).
    info: Arc<Mutex<DeviceInfo>>,
    /// Set once we present our public key during first-time pairing; the
    /// device then waits for the user to approve on-screen (handshake bound
    /// widens from 15s to 300s while this is true).
    awaiting_confirm: bool,
    /// Protocol version the peer declared in CNXN; decides whether `data_crc32` is verified.
    peer_version: u32,
    /// Commands/write events received during the handshake must not be dropped (their oneshots would never complete);
    /// they are buffered and processed in order once the handshake finishes.
    deferred: VecDeque<Event>,
}

impl Actor {
    /// Effective per-packet cap for *outbound* WRTEs: the smaller of what we
    /// advertised and what the device advertised. Until the device's CNXN
    /// arrives, falls back to our own max_data.
    fn effective_max_data(&self) -> u32 {
        if self.peer_max_data > 0 {
            self.max_data.min(self.peer_max_data)
        } else {
            self.max_data
        }
    }
}

impl Actor {
    fn send_raw(&self, msg: &AdbMessage) -> Result<()> {
        self.raw_tx
            .send(msg.encode())
            .context("device link closed")?;
        Ok(())
    }

    /// Wait for device bytes from the event stream (commands/writes are ignored during the handshake).
    fn recv_raw_timeout(&mut self, timeout: std::time::Duration) -> RecvTimeout<Vec<u8>> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let remain = deadline.saturating_duration_since(std::time::Instant::now());
            match self.events_rx.recv_timeout(remain) {
                RecvTimeout::Data(Event::Raw(Some(b))) => return RecvTimeout::Data(b),
                RecvTimeout::Data(Event::Raw(None)) => return RecvTimeout::Closed,
                RecvTimeout::Data(ev) => {
                    self.deferred.push_back(ev);
                    continue;
                }
                RecvTimeout::Closed => return RecvTimeout::Closed,
                RecvTimeout::Timeout => return RecvTimeout::Timeout,
            }
        }
    }

    /// Perform the CNXN/AUTH handshake. Returns once the device is connected
    /// AND authenticated.
    ///
    /// The ADB auth handshake (see AOSP `adb_auth.cpp` / `adb_auth_host.cpp`):
    ///   1. We send `A_CNXN` (our banner/max-data).
    ///   2. The device replies with `A_AUTH(TOKEN, random_token)` — *before*
    ///      any CNXN — because auth is always performed first.
    ///   3. We sign the **token alone** (SHA1 + PKCS#1 v1.5; the device only
    ///      ever verifies the raw token) and reply `A_AUTH(SIGNATURE)`.
    ///   4. If the key is known/trusted, the device replies with `A_CNXN`
    ///      signalling "ready & authorized" — that is our completion. (If auth
    ///      is disabled on the device it sends `A_CNXN` immediately instead.)
    ///   5. If the key is unknown, the device asks for our public key
    ///      (`A_AUTH(RSAPUBLICKEY)`); we present it and wait for the user to
    ///      approve on-device (which then yields the ready `A_CNXN`).
    ///
    /// A device `A_CNXN` is always the *final* handshake message, so we return
    /// as soon as we see one — there is no "initial CNXN before auth" in the
    /// real protocol.
    fn handshake(&mut self) -> Result<()> {
        // ADB identity string format is "<systemtype>:<serialno>:<banner>"
        // (protocol.txt). We are the host side, so systemtype = "host" with an
        // empty serial number.
        // `features=` is mandatory: adbd enables services based on the host banner,
        // e.g. without `shell_v2` it rejects `shell,v2,raw:` and falls back to v1.
        let banner_bytes =
            format!("host::features={}\0", crate::protocol::host::features()).into_bytes();
        self.send_raw(&AdbMessage::new(
            A_CNXN,
            ADB_VERSION,
            self.max_data,
            banner_bytes.clone(),
        ))?;

        // adbd can drop the very first CNXN while it is still spinning up (the
        // device first appears as `offline`); adb itself answers this by
        // re-sending CNXN, so we mirror that instead of giving up at 15s.
        let start = std::time::Instant::now();
        let mut got_any = false;
        // A second TOKEN after a rejected SIGNATURE means this key is unknown.
        // At that point AOSP presents the public key for on-device approval;
        // endlessly signing each new challenge can never complete pairing.
        let mut sent_signature = false;
        loop {
            // Timeout policy:
            //  * awaiting on-screen approval -> 300s (user may be slow to tap).
            //  * before we've received *any* reply -> 5s, then re-send CNXN.
            //  * after the first reply -> 15s inactivity bound.
            let timeout = if self.awaiting_confirm {
                std::time::Duration::from_secs(300)
            } else if !got_any {
                std::time::Duration::from_secs(5)
            } else {
                std::time::Duration::from_secs(15)
            };
            let bytes = match self.recv_raw_timeout(timeout) {
                RecvTimeout::Data(b) => b,
                RecvTimeout::Closed => {
                    return Err(crate::anyhow!("device link closed during handshake"));
                }
                RecvTimeout::Timeout if self.awaiting_confirm => {
                    return Err(crate::anyhow!(
                        "device handshake timed out while waiting for on-device approval \
                     (300s) — did you tap \"Allow\" in the USB debugging dialog?"
                    ));
                }
                RecvTimeout::Timeout if !got_any => {
                    if start.elapsed() > std::time::Duration::from_secs(60) {
                        return Err(crate::anyhow!(
                            "device handshake timed out (no reply within 60s — is USB debugging \
                             enabled and the device authorized?)"
                        ));
                    }
                    debug!("handshake: no reply to CNXN within 5s; resending");
                    self.send_raw(&AdbMessage::new(
                        A_CNXN,
                        ADB_VERSION,
                        self.max_data,
                        banner_bytes.clone(),
                    ))?;
                    continue;
                }
                RecvTimeout::Timeout => {
                    return Err(crate::anyhow!(
                        "device handshake timed out (no activity within 15s — is USB debugging enabled?)"
                    ));
                }
            };
            got_any = true;
            self.inbuf.extend_from_slice(&bytes);
            debug!(
                "handshake recv {} bytes (inbuf len {}): {}",
                bytes.len(),
                self.inbuf.len(),
                hex_dump(&bytes)
            );
            loop {
                match decode_message_ex(&self.inbuf, self.peer_version < A_VERSION_SKIP_CHECKSUM) {
                    DecodeOutcome::Ok(msg, consumed) => {
                        self.inbuf.drain(..consumed);
                        debug!(
                            "handshake decoded cmd={:#x} arg0={} arg1={} len={} data={}",
                            msg.command,
                            msg.arg0,
                            msg.arg1,
                            msg.data.len(),
                            hex_dump(&msg.data)
                        );
                        match msg.command {
                            A_CNXN => {
                                // A device CNXN always means "ready & authorized" — it
                                // is the final message of the handshake (sent after a
                                // successful AUTH, or immediately when auth is disabled
                                // on the device). Return on the first one we see.
                                // `arg1` carries the device's max payload size; adopt it
                                // (capped against our own) as the outbound WRTE limit.
                                self.peer_version = msg.arg0;
                                *self.info.lock().unwrap() = parse_device_info(&msg.data);
                                if msg.arg1 > 0 {
                                    self.peer_max_data = msg.arg1;
                                }
                                debug!(
                                    "recv device CNXN — handshake complete (peer maxdata {})",
                                    self.peer_max_data
                                );
                                return Ok(());
                            }
                            A_AUTH => match msg.arg0 {
                                ADB_AUTH_TOKEN => {
                                    if sent_signature {
                                        // The previous key was rejected. Present its public
                                        // key (NUL-terminated) so the device can ask the user
                                        // to authorize it instead of looping on signatures.
                                        let mut payload =
                                            self.auth.public_key_string.as_bytes().to_vec();
                                        payload.push(0);
                                        self.send_raw(&AdbMessage::new(
                                            A_AUTH,
                                            ADB_AUTH_RSAPUBLICKEY,
                                            0,
                                            payload,
                                        ))?;
                                        sent_signature = false;
                                        self.awaiting_confirm = true;
                                        info!(
                                            "device rejected our signature — approve USB debugging on the device"
                                        );
                                    } else {
                                        let sig = self.auth.sign_token(&msg.data)?;
                                        self.send_raw(&AdbMessage::new(
                                            A_AUTH,
                                            ADB_AUTH_SIGNATURE,
                                            0,
                                            sig,
                                        ))?;
                                        sent_signature = true;
                                        debug!("sent AUTH signature for device token");
                                    }
                                }
                                ADB_AUTH_RSAPUBLICKEY => {
                                    // This subtype is host -> device in ADB. Do not mirror it
                                    // back if a broken peer sends it to us.
                                    debug!("ignoring unexpected AUTH RSAPUBLICKEY from device");
                                }
                                _ => debug!("recv AUTH subcommand {}", msg.arg0),
                            },
                            other => {
                                debug!("recv unexpected command during handshake: {:#x}", other)
                            }
                        }
                    }
                    DecodeOutcome::Incomplete => break,
                    DecodeOutcome::Invalid => {
                        return Err(crate::anyhow!(
                            "handshake: corrupt frame (bad magic/crc) — tearing down"
                        ));
                    }
                }
            }
        }
    }

    fn run(mut self) {
        let connected = match self.handshake() {
            Ok(()) => true,
            Err(e) => {
                warn!("adb transport handshake failed: {e:#}");
                false
            }
        };
        if !connected {
            return;
        }
        // Only advertise readiness once the handshake has actually succeeded;
        // otherwise a dead actor would be registered as "connected".
        self.ready.notify_one();
        debug!("adb transport handshake complete");
        loop {
            let next = match self.deferred.pop_front() {
                Some(ev) => Some(ev),
                None => self.events_rx.recv(),
            };
            match next {
                None => break,
                Some(Event::Cmd(None)) | Some(Event::Raw(None)) | Some(Event::Out(None)) => break,
                Some(Event::Cmd(Some(ActorCmd::Open { service, reply }))) => {
                    let local_id = self.next_id;
                    self.next_id += 1;
                    debug!("open stream local_id={local_id} service={service:?}");
                    let (in_tx, in_rx) = mpsc::channel::<Option<Vec<u8>>>(64);
                    self.streams.insert(
                        local_id,
                        StreamState {
                            in_tx,
                            remote_id: 0,
                            // Outbound window: the device can accept up to its own
                            // maxdata, so grant based on the negotiated effective cap.
                            credit: self.effective_max_data(),
                            pending: VecDeque::new(),
                        },
                    );
                    let handle = StreamHandle {
                        local_id,
                        out_tx: self.out_tx.clone(),
                        in_rx,
                        cmd_tx: self.cmd_tx.clone(),
                    };
                    // ADB destination is a NUL-terminated string.
                    let mut destination = service.into_bytes();
                    destination.push(0);
                    let open = AdbMessage::new(A_OPEN, local_id, 0, destination);
                    let _ = self.raw_tx.send(open.encode());
                    let _ = reply.send(Ok(handle));
                }
                Some(Event::Cmd(Some(ActorCmd::CloseStream { local_id }))) => {
                    self.close_stream(local_id, true)
                }
                Some(Event::Cmd(Some(ActorCmd::Ping))) => {}
                Some(Event::Cmd(Some(ActorCmd::Shutdown))) => break,
                Some(Event::Raw(Some(b))) => {
                    self.inbuf.extend_from_slice(&b);
                    loop {
                        match decode_message_ex(
                            &self.inbuf,
                            self.peer_version < A_VERSION_SKIP_CHECKSUM,
                        ) {
                            DecodeOutcome::Ok(msg, consumed) => {
                                self.inbuf.drain(..consumed);
                                debug!(
                                    "recv from device: {} arg0={} arg1={} len={}",
                                    cmd_name(msg.command),
                                    msg.arg0,
                                    msg.arg1,
                                    msg.data.len()
                                );
                                self.handle_device_message(msg);
                            }
                            DecodeOutcome::Incomplete => break,
                            DecodeOutcome::Invalid => {
                                warn!(
                                    "recv corrupt frame (bad magic/crc) — tearing down connection"
                                );
                                return;
                            }
                        }
                    }
                }
                Some(Event::Out(Some((local_id, data)))) => {
                    if let Some(st) = self.streams.get_mut(&local_id) {
                        st.pending.push_back(data);
                    }
                    self.flush_stream(local_id);
                }
            }
        }
    }

    fn handle_device_message(&mut self, msg: AdbMessage) {
        crate::trace!(
            "<- {} arg0={} arg1={} len={}",
            cmd_name(msg.command),
            msg.arg0,
            msg.arg1,
            msg.data.len()
        );
        match msg.command {
            A_OKAY => {
                let local = msg.arg1;
                let remote = msg.arg0;
                debug!("device A_OKAY local={local} remote={remote}");
                let cap = self.effective_max_data();
                if let Some(st) = self.streams.get_mut(&local) {
                    st.remote_id = remote;
                    // Grant outbound window in units of the negotiated cap
                    // (peer's maxdata governs how much we may send to it).
                    st.credit = st.credit.saturating_add(cap);
                }
                self.flush_stream(local);
            }
            A_WRTE => {
                let local = msg.arg1;
                let remote = msg.arg0;
                debug!(
                    "device A_WRTE local={local} remote={remote} len={}",
                    msg.data.len()
                );
                if let Some(st) = self.streams.get_mut(&local) {
                    st.remote_id = remote;
                    let _ = st.in_tx.send(Some(msg.data));
                }
                let okay = AdbMessage::new(A_OKAY, local, remote, Vec::new());
                let _ = self.raw_tx.send(okay.encode());
            }
            A_CLSE => {
                let local = msg.arg1;
                let remote = msg.arg0;
                self.close_stream(local, false);
                // Acknowledge the close with a CLSE (not OKAY): ADB closes a
                // stream bidirectionally, and replying OKAY leaves the device
                // side half-open, leaking its stream slots across commands.
                let clse = AdbMessage::new(A_CLSE, local, remote, Vec::new());
                let _ = self.raw_tx.send(clse.encode());
            }
            A_OPEN => {
                // Device-initiated (reverse) stream. The payload is the
                // *host-side* target spec (e.g. "tcp:8081") that adbd has
                // paired with a device-side connection; the host connects to
                // it and bridges bytes bidirectionally. No mapping table is
                // needed — the device tells us exactly where to connect.
                let remote_id = msg.arg0;
                let spec = String::from_utf8_lossy(&msg.data)
                    .trim_end_matches('\0')
                    .to_string();
                debug!("device-initiated OPEN (reverse) remote_id={remote_id} spec={spec:?}");
                if remote_id == 0 || spec.is_empty() {
                    // Malformed request; refuse.
                    let clse = AdbMessage::new(A_CLSE, msg.arg1, msg.arg0, Vec::new());
                    let _ = self.raw_tx.send(clse.encode());
                    return;
                }
                let local_id = self.next_id;
                self.next_id += 1;
                let (in_tx, in_rx) = mpsc::channel::<Option<Vec<u8>>>(64);
                self.streams.insert(
                    local_id,
                    StreamState {
                        in_tx,
                        remote_id,
                        credit: self.effective_max_data(),
                        pending: VecDeque::new(),
                    },
                );
                // Acknowledge the open (OKAY(arg0=our id, arg1=device id)).
                let okay = AdbMessage::new(A_OKAY, local_id, remote_id, Vec::new());
                let _ = self.raw_tx.send(okay.encode());
                // Bridge: connect to the host target and pump bytes both ways.
                let out_tx = self.out_tx.clone();
                let cmd_tx = self.cmd_tx.clone();
                std::thread::spawn(move || {
                    bridge_reverse(local_id, &spec, out_tx, cmd_tx, in_rx);
                });
            }
            A_CNXN => {}
            _ => {}
        }
    }

    fn close_stream(&mut self, local_id: u32, send_clse: bool) {
        if let Some(st) = self.streams.remove(&local_id) {
            let _ = st.in_tx.try_send(None);
            if send_clse && st.remote_id != 0 {
                let clse = AdbMessage::new(A_CLSE, local_id, st.remote_id, Vec::new());
                let _ = self.raw_tx.try_send(clse.encode());
            }
        }
    }

    fn flush_stream(&mut self, local_id: u32) {
        let (remote_id, mut credit) = match self.streams.get(&local_id) {
            Some(st) if st.remote_id != 0 => (st.remote_id, st.credit),
            _ => return,
        };
        // Per-packet cap: never emit a WRTE whose payload exceeds the smaller
        // of our advertised maxdata and the device's (AOSP protocol.txt: the
        // payload MUST be <= the recipient's maxdata, else the device closes
        // the link).
        let max_payload = self.effective_max_data() as usize;
        // Pull pending chunks while the stream exists and has data queued.
        while let Some(data) = self
            .streams
            .get_mut(&local_id)
            .and_then(|st| st.pending.pop_front())
        {
            // Split an over-long chunk into per-packet pieces so a single large
            // write (e.g. a big `pull` block or shell stdin) is never stuck
            // behind the maxdata cap.
            let chunk = data.len().min(max_payload);
            let (to_send, rest) = data.split_at(chunk);
            if !rest.is_empty()
                && let Some(st) = self.streams.get_mut(&local_id)
            {
                st.pending.push_front(rest.to_vec());
            }
            let len = to_send.len() as u32;
            if len > credit {
                // Not enough flow-control window for even this piece; re-queue
                // it whole and stop until the device OKAYs more credit.
                if let Some(st) = self.streams.get_mut(&local_id) {
                    st.pending.push_front(to_send.to_vec());
                }
                break;
            }
            if self
                .raw_tx
                .send(AdbMessage::encode_parts(
                    A_WRTE, local_id, remote_id, to_send,
                ))
                .is_err()
            {
                return;
            }
            credit -= len;
        }
        if let Some(st) = self.streams.get_mut(&local_id) {
            st.credit = credit;
        }
    }
}

/// Compact hex dump for debug logging (groups bytes into pairs).
fn hex_dump(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 3);
    for (i, byte) in b.iter().enumerate() {
        if i > 0 && i % 16 == 0 {
            s.push(' ');
        }
        s.push_str(&format!("{byte:02x}"));
        if i % 2 == 1 {
            s.push(' ');
        }
    }
    s.trim_end().to_string()
}

/// Bridge a device-initiated (reverse) stream to a host-side TCP target.
///
/// `spec` is the host target (e.g. `tcp:8081`); we connect to it and pump
/// bytes in both directions:
///   * host target -> device: read the socket, send via `out_tx(local_id)` so
///     the actor emits `WRTE`s (respecting flow control and maxdata).
///   * device -> host target: drain `in_rx` (fed by the actor from `WRTE`s)
///     and write to the socket.
///
/// When either side closes, the stream is closed (CLSE to the device).
fn bridge_reverse(
    local_id: u32,
    spec: &str,
    out_tx: mpsc::Sender<(u32, Vec<u8>)>,
    cmd_tx: mpsc::Sender<ActorCmd>,
    in_rx: mpsc::Receiver<Option<Vec<u8>>>,
) {
    let sock = match TcpStream::connect(spec) {
        Ok(s) => {
            let _ = s.set_nodelay(true);
            s
        }
        Err(e) => {
            warn!("reverse connect to {spec} failed: {e:#}");
            let _ = cmd_tx.send(ActorCmd::CloseStream { local_id });
            return;
        }
    };
    let mut sw = sock;
    let mut sr = match sw.try_clone() {
        Ok(s) => s,
        Err(e) => {
            warn!("reverse connect to {spec} failed to clone socket: {e}");
            let _ = cmd_tx.send(ActorCmd::CloseStream { local_id });
            return;
        }
    };
    let w = out_tx.clone();
    let c = cmd_tx.clone();
    let t1 = std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match sr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.send((local_id, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = c.send(ActorCmd::CloseStream { local_id });
    });
    let t2 = std::thread::spawn(move || {
        while let Some(Some(data)) = in_rx.recv() {
            if sw.write_all(&data).is_err() {
                break;
            }
        }
        let _ = sw.shutdown(std::net::Shutdown::Write);
    });
    let _ = t1.join();
    let _ = t2.join();
}

/// Spawn the multiplexing actor over the provided raw byte channels.
pub fn spawn_connection(
    raw_rx: mpsc::Receiver<Vec<u8>>,
    raw_tx: mpsc::Sender<Vec<u8>>,
    max_data: u32,
    auth: Arc<AuthKey>,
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
    let actor = Actor {
        events_rx: ev_rx,
        raw_tx,
        out_tx: out_tx.clone(),
        cmd_tx: cmd_tx.clone(),
        streams: HashMap::new(),
        next_id: 1,
        max_data,
        peer_max_data: 0,
        auth,
        inbuf: Vec::new(),
        ready: ready.clone(),
        info: info.clone(),
        peer_version: ADB_VERSION,
        awaiting_confirm: false,
        deferred: VecDeque::new(),
    };
    std::thread::spawn(move || {
        actor.run();
    });
    Ok(DeviceConnection {
        cmd_tx,
        ready,
        info,
    })
}

#[cfg(test)]
mod tests {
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
                .send(
                    AdbMessage::new(A_CNXN, ADB_VERSION, 4096, b"device::test\0".to_vec()).encode(),
                )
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
}
