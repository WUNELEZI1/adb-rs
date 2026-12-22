//! Transport actor: the single thread that owns one device connection. It
//! performs the CNXN/AUTH handshake, decodes inbound frames and multiplexes
//! logical streams against per-stream credit windows.

use crate::auth::AuthKey;
use crate::error::{Context, Result};
use crate::runtime::{Notify, RecvTimeout, mpsc};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use super::bridge::bridge_reverse;
use super::message::{
    A_AUTH, A_CLSE, A_CNXN, A_OKAY, A_OPEN, A_VERSION_SKIP_CHECKSUM, A_WRTE, ADB_AUTH_RSAPUBLICKEY,
    ADB_AUTH_SIGNATURE, ADB_AUTH_TOKEN, ADB_VERSION, AdbMessage, DecodeOutcome, cmd_name,
    decode_message_ex, hex_dump,
};
use super::stream::{ActorCmd, DeviceInfo, StreamHandle, parse_device_info};

struct StreamState {
    in_tx: mpsc::Sender<Option<Vec<u8>>>,
    remote_id: u32,
    credit: u32,
    pending: VecDeque<Vec<u8>>,
}

/// Merged events: device bytes / control commands / stream writes.
///
/// All three sources (reader thread, command sender, stream writers) feed one channel,
/// so the actor just blocks on a single channel and no `select!` is needed.
pub(super) enum Event {
    Raw(Option<Vec<u8>>),
    Cmd(Option<ActorCmd>),
    Out(Option<(u32, Vec<u8>)>),
}

pub(super) struct Actor {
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
    /// The TCP layer already sent our CNXN (to intercept STLS and upgrade to TLS first).
    initial_cnxn_sent: bool,
}

impl Actor {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        events_rx: mpsc::Receiver<Event>,
        raw_tx: mpsc::Sender<Vec<u8>>,
        out_tx: mpsc::Sender<(u32, Vec<u8>)>,
        cmd_tx: mpsc::Sender<ActorCmd>,
        max_data: u32,
        auth: Arc<AuthKey>,
        ready: Arc<Notify>,
        info: Arc<Mutex<DeviceInfo>>,
        initial_cnxn_sent: bool,
    ) -> Self {
        Self {
            events_rx,
            raw_tx,
            out_tx,
            cmd_tx,
            streams: HashMap::new(),
            next_id: 1,
            max_data,
            peer_max_data: 0,
            auth,
            inbuf: Vec::new(),
            ready,
            info,
            awaiting_confirm: false,
            peer_version: ADB_VERSION,
            deferred: VecDeque::new(),
            initial_cnxn_sent,
        }
    }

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
        if !self.initial_cnxn_sent {
            self.send_raw(&AdbMessage::new(
                A_CNXN,
                ADB_VERSION,
                self.max_data,
                banner_bytes.clone(),
            ))?;
        }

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

    pub(super) fn run(mut self) {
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
                    let handle = StreamHandle::new(
                        local_id,
                        self.out_tx.clone(),
                        in_rx,
                        self.cmd_tx.clone(),
                    );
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
