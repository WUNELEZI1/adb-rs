//! USB transport: opens an ADB USB interface via `nusb`, runs blocking
//! bulk-transfer threads, and bridges the byte stream into [`spawn_connection`].

use anyhow::{Context, Result};
use nusb::descriptors::TransferType;
use nusb::transfer::{Bulk, Direction, In, Out, TransferError};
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
const ADB_PROTOCOL: u8 = 1;

/// A discovered ADB USB device.
pub struct UsbDevice {
    pub info: DeviceInfo,
    pub interface_number: u8,
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

/// Enumerate currently attached ADB USB devices.
pub async fn enumerate_usb() -> Result<Vec<UsbDevice>> {
    let mut out = Vec::new();
    let devices = nusb::list_devices()
        .await
        .map_err(|e| anyhow::anyhow!("enumerate USB devices: {e}"))?;
    for info in devices {
        let iface = info.interfaces().find(|i| {
            i.class() == ADB_CLASS && i.subclass() == ADB_SUBCLASS && i.protocol() == ADB_PROTOCOL
        });
        if let Some(iface) = iface {
            // Capture everything we need before moving the owning `DeviceInfo`.
            let interface_number = iface.interface_number();
            let serial = info.serial_number().map(|s| s.to_string()).unwrap_or_default();
            let vendor_id = info.vendor_id();
            let product_id = info.product_id();
            out.push(UsbDevice {
                info,
                interface_number,
                serial,
                vendor_id,
                product_id,
            });
        }
    }
    Ok(out)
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
    let interface = device
        .claim_interface(dev.interface_number)
        .await
        .context("claim ADB interface")?;
    let (out_addr, in_addr) = find_endpoints(&interface)?;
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
    std::thread::spawn(move || {
        let timeout = Duration::from_secs(30);
        loop {
            let buf = ep_in.allocate(ADB_MAX_DATA_USB as usize);
            let comp = ep_in.transfer_blocking(buf, timeout);
            match comp.status {
                Ok(()) => {
                    let n = comp.actual_len;
                    if n == 0 {
                        continue;
                    }
                    let data = comp.buffer[..n].to_vec();
                    if dev_tx.blocking_send(data).is_err() {
                        break;
                    }
                }
                Err(TransferError::Disconnected) | Err(TransferError::Fault) => {
                    debug!("usb bulk-in transfer ended: device gone");
                    break;
                }
                Err(e) => {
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
            loop {
                let comp = ep_out.transfer_blocking(pending, timeout);
                match comp.status {
                    Ok(()) => break,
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
    Ok((conn, serial))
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
