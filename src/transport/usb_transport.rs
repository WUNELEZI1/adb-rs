//! USB transport: opens an ADB USB interface via `nusb`, runs blocking
//! bulk-transfer threads, and bridges the byte stream into [`spawn_connection`].

use anyhow::{Context, Result};
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, Direction, In, Out, TransferError};
use nusb::MaybeFuture;
use nusb::Device;
use nusb::DeviceInfo;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::debug;

use crate::auth::AuthKey;
use crate::transport::{spawn_connection, DeviceConnection, ADB_MAX_DATA_USB};

const ADB_CLASS: u8 = 255;
const ADB_SUBCLASS: u8 = 66;
// ADB interface protocol is normally 1, but some devices (e.g. MediaTek
// gadgets) report 0 or other non-1 values on the same 255/66 interface.
// Subclass 0x42 under vendor class 0xFF is the unambiguous Android ADB marker,
// so we match on class+subclass and accept any protocol — mirroring what
// adb.exe does on these devices.

/// A discovered ADB USB device.
pub struct UsbDevice {
    pub info: DeviceInfo,
    /// Candidate ADB interface numbers (every interface matching the Android
    /// ADB class 255/66 marker). Some composite gadgets expose more than one
    /// such interface (e.g. MediaTek `VID_0E8D&PID_201X` reports iface 0 *and*
    /// iface 1 as 255/66, but only one actually carries the ADB endpoints the
    /// device answers on). We try them in order and keep the first that
    /// successfully handshakes.
    pub interface_numbers: Vec<u8>,
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

/// Enumerate currently attached ADB USB devices.
///
/// `nusb`'s descriptor probe can transiently fail on some devices (observed
/// with MediaTek composite gadgets: `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_
/// CONNECTION` returns ERROR_GEN_FAILURE and the ADB interface is reported
/// with class 0 instead of 255/66). We retry the whole enumeration many times
/// so a flaky window doesn't make the device disappear — the device alternates
/// between a good probe (interface class 255/66) and a failed one (class 0),
/// so riding out the bad window is all we need.
pub async fn enumerate_usb() -> Result<Vec<UsbDevice>> {
    let mut last = Vec::new();
    for attempt in 0..12u32 {
        let mut out = Vec::new();
        let devices = nusb::list_devices()
            .await
            .map_err(|e| anyhow::anyhow!("enumerate USB devices: {e}"))?;
        let mut total = 0usize;
        for info in devices {
            total += 1;
            debug!(
                "enumerate_usb: device vid={:04x} pid={:04x} class={} subclass={} protocol={} ({} interface(s))",
                info.vendor_id(),
                info.product_id(),
                info.class(),
                info.subclass(),
                info.protocol(),
                info.interfaces().count(),
            );
            for i in info.interfaces() {
                debug!(
                    "  iface {}: class={} subclass={} protocol={}",
                    i.interface_number(),
                    i.class(),
                    i.subclass(),
                    i.protocol(),
                );
            }
            let ifaces: Vec<u8> = info
                .interfaces()
                .filter(|i| i.class() == ADB_CLASS && i.subclass() == ADB_SUBCLASS)
                .map(|i| i.interface_number())
                .collect();
            if !ifaces.is_empty() {
                // Capture everything we need before moving the owning `DeviceInfo`.
                let serial = info.serial_number().map(|s| s.to_string()).unwrap_or_default();
                let vendor_id = info.vendor_id();
                let product_id = info.product_id();
                out.push(UsbDevice {
                    info,
                    interface_numbers: ifaces,
                    serial,
                    vendor_id,
                    product_id,
                });
            }
        }
        debug!(
            "enumerate_usb: nusb returned {} device(s), {} matched ADB interface (attempt {})",
            total,
            out.len(),
            attempt
        );
        last = out;
        if !last.is_empty() {
            break;
        }
        // Brief pause before retrying the flaky probe.
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(last)
}

/// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus
/// the device's *real* serial number (read from the USB iSerial string
/// descriptor). `nusb` does not populate `serial_number()` during enumeration
/// on Windows, so we must open the device and fetch the string descriptor
/// ourselves — this is exactly what `adb` does, and it yields the real SN
/// (e.g. `NYJNW19826000923`) instead of the `VID:PID` fallback.
pub async fn connect_usb(dev: &UsbDevice, auth: Arc<AuthKey>) -> Result<(DeviceConnection, String)> {
    let device = dev.info.open().await.context("open USB device")?;
    let serial = read_serial_number(&device).await
        .unwrap_or_else(|| format!("{:04x}:{:04x}", dev.vendor_id, dev.product_id));

    // Some composite gadgets (e.g. MediaTek `VID_0E8D&PID_201X`) expose more
    // than one interface matching the Android ADB class 255/66 marker, but only
    // one actually carries the ADB endpoints the device answers on. Trying the
    // wrong one yields immediate `device gone` transfers. So we attempt each
    // candidate interface in turn and keep the first that successfully
    // handshakes. The per-interface handshake is bounded by a short timeout so
    // a dead interface fails fast and we move on.
    let mut last_err = None;
    for &iface_num in &dev.interface_numbers {
        match try_connect_interface(&device, iface_num, auth.clone()).await {
            Ok((conn, used_iface)) => {
                debug!("usb claimed interface {used_iface}; probing handshake");
                // Probe this interface for a short window. A wrong interface dies
                // within ~100ms (device-gone), so we abort early as soon as the
                // actor is detected dead rather than blocking the full timeout.
                // A good interface notifies `ready` (or pings alive) and we commit.
                let committed = tokio::time::timeout(std::time::Duration::from_secs(8), async {
                    conn.wait_ready().await
                })
                .await
                .is_ok()
                    || conn.ping().await;
                if committed {
                    return Ok((conn, serial.clone()));
                }
                debug!("interface {used_iface} did not handshake; trying next");
                conn.shutdown().await;
                continue;
            }
            Err(e) => {
                debug!("interface {iface_num} connect failed: {e:#}");
                last_err = Some(e);
                continue;
            }
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no ADB interface could be opened")))
}

/// Try to bring up one candidate ADB interface: claim it, locate bulk
/// endpoints, spawn the transport actor, and return the connection together
/// with the interface number that was used.
async fn try_connect_interface(
    device: &Device,
    iface_num: u8,
    auth: Arc<AuthKey>,
) -> Result<(DeviceConnection, u8)> {
    let interface = device
        .claim_interface(iface_num)
        .await
        .with_context(|| format!("claim ADB interface {iface_num}"))?;
    let (out_addr, in_addr) = find_endpoints(&interface)
        .with_context(|| format!("find endpoints on interface {iface_num}"))?;
    debug!(
        "adb usb endpoints: out={:#04x} in={:#04x} (iface={})",
        out_addr, in_addr, iface_num
    );
    let mut ep_out = interface
        .endpoint::<Bulk, Out>(out_addr)
        .context("open bulk-out endpoint")?;
    let mut ep_in = interface
        .endpoint::<Bulk, In>(in_addr)
        .context("open bulk-in endpoint")?;

    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, mut to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    // Bulk-IN reader thread (blocking USB transfers).
    //
    // A bulk-IN read blocks until the device sends data OR the device is
    // removed. A *timeout* is reported as `TransferError::Cancelled` and is NOT
    // fatal — it just means the device was idle — so we must resubmit and keep
    // the link alive. Breaking on timeout would kill the device actor after a
    // few idle seconds, causing later commands to fail with "device actor is
    // down". Only a real disconnect/fault tears the connection down.
    //
    // A `Stall` means the endpoint is halted; per nusb's contract we must
    // `clear_halt` it before resubmitting, otherwise the endpoint stays wedged
    // and the device eventually drops the link.
    std::thread::spawn(move || {
        let timeout = Duration::from_secs(30);
        // Count consecutive stalls so we only reset the pipe as a *last-resort*
        // recovery after it is clearly wedged, never on the first one.
        let mut consecutive_stalls: u32 = 0;
        loop {
            let buf = ep_in.allocate(ADB_MAX_DATA_USB as usize);
            let comp = ep_in.transfer_blocking(buf, timeout);
            match comp.status {
                Ok(()) => {
                    consecutive_stalls = 0;
                    let n = comp.actual_len;
                    if n == 0 {
                        continue;
                    }
                    let data = comp.buffer[..n].to_vec();
                    debug!("usb bulk-in received {n} bytes");
                    if dev_tx.blocking_send(data).is_err() {
                        break;
                    }
                }
                Err(TransferError::Stall) => {
                    consecutive_stalls += 1;
                    if consecutive_stalls % 200 == 0 {
                        // Genuinely wedged after many retries: reset the pipe as
                        // a last resort. NOTE: on the MediaTek device a *first*
                        // stall right after CNXN is a benign "pipe not ready"
                        // (ERROR_GEN_FAILURE) that simply needs a resubmit —
                        // calling WinUsb_ResetPipe here would drop the link.
                        debug!(
                            "usb bulk-in persistently stalled ({}); clearing halt as last resort",
                            consecutive_stalls
                        );
                        let _ = ep_in.clear_halt().wait();
                    } else {
                        debug!("usb bulk-in stalled; resubmitting read (no pipe reset)");
                    }
                    // Throttle so a wedged endpoint can't spin the CPU at 100%.
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(TransferError::Disconnected) | Err(TransferError::Fault) => {
                    debug!("usb bulk-in transfer ended: device gone");
                    break;
                }
                Err(e) => {
                    consecutive_stalls = 0;
                    debug!("usb bulk-in retryable error (ignored): {e}");
                    continue;
                }
            }
        }
    });

    // Bulk-OUT writer thread.
    std::thread::spawn(move || {
        let timeout = Duration::from_secs(5);
        loop {
            let bytes = match to_dev_rx.blocking_recv() {
                Some(b) => b,
                None => break,
            };
            let mut buf = ep_out.allocate(bytes.len());
            buf.extend_from_slice(&bytes);
            // Resubmit on retryable errors; only a real disconnect/fault stops us.
            let mut pending = buf;
            let mut consecutive_stalls: u32 = 0;
            loop {
                let comp = ep_out.transfer_blocking(pending, timeout);
                match comp.status {
                    Ok(()) => {
                        debug!("usb bulk-out wrote {} bytes", bytes.len());
                        break;
                    }
                    Err(TransferError::Stall) => {
                        consecutive_stalls += 1;
                        if consecutive_stalls % 200 == 0 {
                            debug!(
                                "usb bulk-out persistently stalled ({}); clearing halt as last resort",
                                consecutive_stalls
                            );
                            let _ = ep_out.clear_halt().wait();
                        } else {
                            debug!("usb bulk-out stalled; resubmitting write (no pipe reset)");
                        }
                        std::thread::sleep(Duration::from_millis(1));
                        pending = comp.buffer;
                        continue;
                    }
                    Err(TransferError::Disconnected) | Err(TransferError::Fault) => return,
                    Err(_) => {
                        pending = comp.buffer;
                        continue;
                    }
                }
            }
        }
    });

    let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth).await?;
    Ok((conn, iface_num))
}

/// Read the device's serial number from its USB iSerial string descriptor.
///
/// Returns `None` if the descriptor is absent, the device has no string index,
/// or any control transfer fails — callers fall back to the `VID:PID` label.
async fn read_serial_number(device: &Device) -> Option<String> {
    let desc = device.device_descriptor();
    let idx = desc.serial_number_string_index()?;
    let timeout = Duration::from_millis(500);
    let mut langs = device
        .get_string_descriptor_supported_languages(timeout)
        .await
        .ok()?;
    let lang = langs.next()?;
    device
        .get_string_descriptor(idx, lang, timeout)
        .await
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn find_endpoints(
    interface: &nusb::Interface,
) -> Result<(u8, u8)> {
    let mut out_addr = None;
    let mut in_addr = None;
    for ep in interface.descriptors().flat_map(|d| d.endpoints()) {
        if ep.transfer_type() == TransferType::Bulk {
            match ep.direction() {
                Direction::Out => out_addr = Some(ep.address()),
                Direction::In => in_addr = Some(ep.address()),
            }
        }
    }
    match (out_addr, in_addr) {
        (Some(o), Some(i)) => Ok((o, i)),
        _ => anyhow::bail!("ADB USB interface is missing bulk endpoints"),
    }
}
