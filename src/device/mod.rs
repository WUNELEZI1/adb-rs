//! Device manager: tracks USB + TCP devices, connects to them, and supports
//! hotplug reconciliation via periodic USB enumeration.

pub mod state;
pub mod tcp;
pub mod usb;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::{Mutex, Notify};
use tracing::{info, warn};

use crate::auth::AuthKey;
use crate::device::state::{ConnectionKind, DeviceState};
use crate::device::tcp::connect_tcp;
use crate::device::usb::{connect_usb_device, discover_usb};
use crate::transport::DeviceConnection;
use crate::transport::usb_transport::UsbDevice;

/// A device tracked by the manager.
#[derive(Clone)]
pub struct ManagedDevice {
    pub serial: String,
    pub kind: ConnectionKind,
    pub state: DeviceState,
    pub connection: DeviceConnection,
    pub addr: Option<SocketAddr>,
}

#[derive(Clone)]
pub struct DeviceManager {
    inner: Arc<Mutex<HashMap<String, ManagedDevice>>>,
    auth: Arc<AuthKey>,
    /// Notified whenever the device set changes (after each USB refresh /
    /// TCP connect / disconnect). `track-devices` and `wait-for-*` subscribe
    /// to this so they don't have to poll on a timer.
    changed: Arc<Notify>,
}

impl DeviceManager {
    pub fn new(auth: Arc<AuthKey>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            auth,
            changed: Arc::new(Notify::new()),
        }
    }

    /// A notify that fires on every change to the managed device set.
    pub fn changed(&self) -> Arc<Notify> {
        self.changed.clone()
    }

    /// Return the serial of the first device matching `kind` (or any device
    /// when `kind` is `None`) that is in the `device` (online) state.
    pub async fn first_matching(&self, kind: Option<ConnectionKind>) -> Option<String> {
        self.list()
            .await
            .into_iter()
            .find(|d| d.state == DeviceState::Online && kind.map_or(true, |k| d.kind == k))
            .map(|d| d.serial)
    }

    pub async fn list(&self) -> Vec<ManagedDevice> {
        self.inner.lock().await.values().cloned().collect()
    }

    pub async fn get(&self, serial: &str) -> Option<DeviceConnection> {
        let guard = self.inner.lock().await;
        if let Some(d) = guard.get(serial) {
            return Some(d.connection.clone());
        }
        // Also resolve by the device's *real* serial number (the value shown in
        // `devices`). This lets `-s <real_serial>` work even though the internal
        // map key may be the `VID:PID` fallback when the USB descriptor serial
        // was unreadable at discovery time.
        for d in guard.values() {
            if d.serial == serial {
                return Some(d.connection.clone());
            }
        }
        None
    }

    pub async fn remove(&self, serial: &str) {
        self.inner.lock().await.remove(serial);
        self.changed.notify_waiters();
    }

    /// Connect to a TCP device and register it under `<ip>:<port>`.
    pub async fn connect_tcp(&self, addr: SocketAddr) -> Result<()> {
        let serial = format!("{}:{}", addr.ip(), addr.port());
        if self.inner.lock().await.contains_key(&serial) {
            anyhow::bail!("already connected to {serial}");
        }
        let conn = connect_tcp(addr, self.auth.clone()).await?;
        self.wait_ready(conn.clone(), &serial).await?;
        self.inner.lock().await.insert(
            serial.clone(),
            ManagedDevice {
                serial,
                kind: ConnectionKind::Tcp,
                state: DeviceState::Online,
                connection: conn,
                addr: Some(addr),
            },
        );
        self.changed.notify_waiters();
        info!("connected TCP device");
        Ok(())
    }

    fn usb_serial(dev: &UsbDevice) -> String {
        if dev.serial.is_empty() {
            format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id)
        } else {
            dev.serial.clone()
        }
    }

    /// Discover USB devices and reconcile the managed set (hotplug).
    pub async fn refresh_usb(&self) -> Result<()> {
        let discovered = discover_usb().await?;
        let present_serials: Vec<String> = discovered.iter().map(Self::usb_serial).collect();

        // Snapshot the USB serials before reconciliation so we can tell whether
        // the set actually changed. `changed` is only notified on a real
        // change — otherwise `track-devices` would re-emit the (identical)
        // list every 3s and `wait-for-*` would be woken spuriously.
        let before: std::collections::HashSet<String> = {
            let guard = self.inner.lock().await;
            guard
                .values()
                .filter(|d| d.kind == ConnectionKind::Usb)
                .map(|d| d.serial.clone())
                .collect()
        };

        // Drop USB devices that are no longer attached.
        {
            let mut guard = self.inner.lock().await;
            let stale: Vec<String> = guard
                .iter()
                .filter(|(_, d)| {
                    d.kind == ConnectionKind::Usb && !present_serials.contains(&d.serial)
                })
                .map(|(s, _)| s.clone())
                .collect();
            for s in stale {
                guard.remove(&s);
            }
        }

        // Reap USB devices whose actor has died (e.g. link reset without an
        // unplug). A zombie entry would otherwise keep answering `transport`
        // lookups but fail every `open_stream` with "device actor is down".
        {
            let serials: Vec<String> = self
                .inner
                .lock()
                .await
                .iter()
                .filter(|(_, d)| d.kind == ConnectionKind::Usb)
                .map(|(s, _)| s.clone())
                .collect();
            for serial in serials {
                let conn = self
                    .inner
                    .lock()
                    .await
                    .get(&serial)
                    .map(|d| d.connection.clone());
                if let Some(conn) = conn {
                    if !conn.ping().await {
                        warn!("USB device {serial} actor is dead; removing");
                        self.inner.lock().await.remove(&serial);
                    }
                }
            }
        }

        // Connect to newly attached USB devices. A physical device can surface
        // as several `MI_xx` interface nodes (e.g. a composite MediaTek part
        // reports the ADB class on more than one interface); group candidates by
        // the serial they advertise and try each, keeping the FIRST that
        // completes the CNXN/AUTH handshake. This avoids locking onto a dead
        // interface (one that answers transfers with ERROR_NO_SUCH_DEVICE) while
        // the working one is never reached.
        let mut by_serial: HashMap<String, Vec<&UsbDevice>> = HashMap::new();
        for dev in &discovered {
            by_serial
                .entry(Self::usb_serial(dev))
                .or_default()
                .push(dev);
        }
        for (serial, candidates) in by_serial {
            if self.inner.lock().await.contains_key(&serial) {
                continue;
            }
            let mut connected = None;
            for dev in candidates {
                match connect_usb_device(dev, self.auth.clone()).await {
                    Ok((conn, real_serial)) => {
                        if self.wait_ready(conn.clone(), &serial).await.is_ok() {
                            connected = Some((conn, real_serial));
                            break;
                        }
                        // Handshake failed on this candidate (its actor is already
                        // torn down by wait_ready's timeout path); try the next.
                    }
                    Err(e) => warn!("failed to connect USB device {serial}: {e:#}"),
                }
            }
            if let Some((conn, real_serial)) = connected {
                self.inner.lock().await.insert(
                    serial.clone(),
                    ManagedDevice {
                        // Display/select by the *real* serial number; the map key
                        // remains the discovery identifier so the hotplug dedupe
                        // keeps working.
                        serial: real_serial,
                        kind: ConnectionKind::Usb,
                        state: DeviceState::Online,
                        connection: conn,
                        addr: None,
                    },
                );
                info!("connected USB device");
            }
        }
        // Wake `track-devices` / `wait-for-*` subscribers only when the managed
        // USB set actually changed (a TCP connect/disconnect notifies on its
        // own path).
        let after: std::collections::HashSet<String> = {
            let guard = self.inner.lock().await;
            guard
                .values()
                .filter(|d| d.kind == ConnectionKind::Usb)
                .map(|d| d.serial.clone())
                .collect()
        };
        if before != after {
            self.changed.notify_waiters();
        }
        Ok(())
    }

    async fn wait_ready(&self, conn: DeviceConnection, serial: &str) -> Result<()> {
        // 60s: comfortably covers first-time pairing (after we present our
        // public key the device waits for the user to tap "Allow" in the USB
        // debugging dialog), while still bounding a truly silent device.
        match tokio::time::timeout(Duration::from_secs(60), conn.wait_ready()).await {
            Ok(()) => Ok(()),
            Err(_) => {
                warn!("device {serial} did not complete handshake in time");
                self.inner.lock().await.remove(serial);
                anyhow::bail!("device {serial} handshake timeout")
            }
        }
    }

    /// Spawn a background task that periodically refreshes USB devices.
    ///
    /// The loop honours `shutdown`: when it is signalled (Ctrl-C or
    /// `kill-server`) the in-flight refresh is cancelled and the task exits, so
    /// the runtime can drain and the process terminate. Without this, the
    /// monitor would outlive the server task and keep the process — and its
    /// log output — alive after a Ctrl-C.
    pub fn start_monitor(&self, shutdown: Arc<Notify>) {
        let dm = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    res = dm.refresh_usb() => {
                        if let Err(e) = res {
                            warn!("usb refresh error: {e:#}");
                        }
                    }
                    _ = shutdown.notified() => break,
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3)) => {}
                    _ = shutdown.notified() => break,
                }
            }
        });
    }
}
