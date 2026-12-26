//! Cross-platform USB ADB transport for Linux/macOS using `nusb`.
//!
//! Windows keeps the in-tree WinUSB backend (`win.rs`) as the high-speed native
//! path. Other platforms use nusb's pure-Rust usbfs/IOKit backends; enumeration
//! matches the ADB interface class (FF/42/01), claims it, and pumps bulk IN/OUT
//! on dedicated threads into the same multiplexing actor as every other transport.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nusb::transfer::{Bulk, In, Out, TransferError};
use nusb::{Device, DeviceId, DeviceInfo, Interface, MaybeFuture};

use crate::auth::AuthKey;
use crate::error::{Context as _, Result};
use crate::runtime::mpsc;
use crate::transport::{ADB_MAX_DATA_USB, DeviceConnection, spawn_connection};

const READ_TIMEOUT: Duration = Duration::from_millis(500);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const STREAM_CHUNK: usize = 64 * 1024;
const ADB_CLASS: u8 = 0xFF;
const ADB_SUBCLASS: u8 = 0x42;
const ADB_PROTOCOL: u8 = 0x01;

/// A discovered ADB USB device on Linux/macOS.
#[derive(Clone)]
pub struct UsbDevice {
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
    id: DeviceId,
    interface: u8,
}

fn interface_matches(class: u8, subclass: u8, protocol: u8) -> bool {
    class == ADB_CLASS && subclass == ADB_SUBCLASS && protocol == ADB_PROTOCOL
}

fn find_adb_interface(info: &DeviceInfo) -> Option<u8> {
    if let Some(i) = info
        .interfaces()
        .find(|i| interface_matches(i.class(), i.subclass(), i.protocol()))
    {
        return Some(i.interface_number());
    }
    // macOS vendor-class devices may not expose an active configuration before
    // opening; open a device only as a fallback so enumeration stays cheap.
    let device = info.open().wait().ok()?;
    if device.active_configuration().is_err() {
        let _ = device.set_configuration(1).wait();
    }
    let cfg = device.active_configuration().ok()?;
    for group in cfg.interfaces() {
        for alt in group.alt_settings() {
            if interface_matches(alt.class(), alt.subclass(), alt.protocol()) {
                return Some(group.interface_number());
            }
        }
    }
    None
}

/// Enumerate attached ADB USB devices.
pub fn enumerate_usb() -> Result<Vec<UsbDevice>> {
    // Containers without USB sysfs (e.g. CI sandboxes) simply have no devices.
    #[cfg(target_os = "linux")]
    if !std::path::Path::new("/sys/bus/usb/devices").exists() {
        return Ok(Vec::new());
    }
    let infos = nusb::list_devices()
        .wait()
        .map_err(|e| crate::anyhow!("failed to list USB devices: {e}"))?;
    let mut out = Vec::new();
    for info in infos {
        let Some(interface) = find_adb_interface(&info) else {
            continue;
        };
        let serial = info
            .serial_number()
            .map(str::to_string)
            .or_else(|| info.get_serial_number_string().wait().ok().flatten())
            .unwrap_or_default();
        out.push(UsbDevice {
            serial,
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
            id: info.id(),
            interface,
        });
    }
    Ok(out)
}

struct Endpoints {
    device: Device,
    interface: Interface,
    reader: nusb::io::EndpointRead<Bulk>,
    writer: nusb::io::EndpointWrite<Bulk>,
}

fn open_endpoints(dev: &UsbDevice) -> Result<Endpoints> {
    let info = nusb::list_devices()
        .wait()
        .map_err(|e| crate::anyhow!("failed to list USB devices: {e}"))?
        .find(|d| d.id() == dev.id)
        .ok_or_else(|| crate::anyhow!("USB device disappeared"))?;
    let device = info
        .open()
        .wait()
        .map_err(|e| crate::anyhow!("open USB device failed: {e}"))?;
    if device.active_configuration().is_err() {
        // Needed on macOS for vendor-class interfaces without a kernel driver.
        device
            .set_configuration(1)
            .wait()
            .map_err(|e| crate::anyhow!("set USB configuration failed: {e}"))?;
    }
    let interface = device
        .detach_and_claim_interface(dev.interface)
        .wait()
        .map_err(|e| crate::anyhow!("claim ADB USB interface failed: {e}"))?;
    let desc = interface
        .descriptor()
        .ok_or_else(|| crate::anyhow!("missing USB interface descriptor"))?;
    let mut bulk_in = None;
    let mut bulk_out = None;
    for ep in desc.endpoints() {
        if ep.transfer_type() != nusb::descriptors::TransferType::Bulk {
            continue;
        }
        let addr = ep.address();
        if addr & 0x80 != 0 {
            bulk_in.get_or_insert(addr);
        } else {
            bulk_out.get_or_insert(addr);
        }
    }
    let bulk_in = bulk_in.ok_or_else(|| crate::anyhow!("ADB interface has no bulk-IN endpoint"))?;
    let bulk_out =
        bulk_out.ok_or_else(|| crate::anyhow!("ADB interface has no bulk-OUT endpoint"))?;

    let ep_in = interface
        .endpoint::<Bulk, In>(bulk_in)
        .map_err(|e| crate::anyhow!("open bulk-IN endpoint failed: {e}"))?;
    let ep_out = interface
        .endpoint::<Bulk, Out>(bulk_out)
        .map_err(|e| crate::anyhow!("open bulk-OUT endpoint failed: {e}"))?;
    let reader = ep_in.reader(STREAM_CHUNK).with_read_timeout(READ_TIMEOUT);
    let writer = ep_out
        .writer(STREAM_CHUNK)
        .with_write_timeout(WRITE_TIMEOUT);
    Ok(Endpoints {
        device,
        interface,
        reader,
        writer,
    })
}

/// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus serial.
pub fn connect_usb(dev: &UsbDevice, auth: Arc<AuthKey>) -> Result<(DeviceConnection, String)> {
    let serial = dev.serial.clone();
    let opened = open_endpoints(dev)?;
    let keepalive = Arc::new(Mutex::new(Some((opened.device, opened.interface))));
    let alive = Arc::new(AtomicBool::new(true));

    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    let mut reader = opened.reader;
    let reader_alive = alive.clone();
    let reader_keepalive = keepalive.clone();
    std::thread::spawn(move || reader_loop(&mut reader, &reader_alive, &dev_tx, &reader_keepalive));

    let mut writer = opened.writer;
    let writer_alive = alive.clone();
    let writer_keepalive = keepalive.clone();
    std::thread::spawn(move || {
        writer_loop(&mut writer, &writer_alive, &to_dev_rx, &writer_keepalive);
    });

    let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
        .context("spawn transport actor")?;
    Ok((conn, serial))
}

fn reader_loop(
    reader: &mut nusb::io::EndpointRead<Bulk>,
    alive: &AtomicBool,
    dev_tx: &mpsc::Sender<Vec<u8>>,
    keepalive: &Arc<Mutex<Option<(Device, Interface)>>>,
) {
    let mut buf = vec![0u8; STREAM_CHUNK];
    loop {
        if !alive.load(Ordering::Acquire) {
            break;
        }
        match reader.read(&mut buf) {
            Ok(0) => {
                // A zero-length bulk packet is not EOF; idle briefly like the WinUSB reader.
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(n) => {
                if dev_tx.blocking_send(buf[..n].to_vec()).is_err() {
                    alive.store(false, Ordering::Release);
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(e)
                if matches!(
                    e.get_ref().and_then(|r| r.downcast_ref::<TransferError>()),
                    Some(TransferError::Cancelled)
                ) =>
            {
                continue;
            }
            Err(e) => {
                crate::debug!("nusb bulk-in error: {e}");
                alive.store(false, Ordering::Release);
                break;
            }
        }
    }
    if let Ok(mut guard) = keepalive.lock() {
        guard.take();
    }
}

fn writer_loop(
    writer: &mut nusb::io::EndpointWrite<Bulk>,
    alive: &AtomicBool,
    to_dev_rx: &mpsc::Receiver<Vec<u8>>,
    keepalive: &Arc<Mutex<Option<(Device, Interface)>>>,
) {
    while let Some(bytes) = to_dev_rx.blocking_recv() {
        if !alive.load(Ordering::Acquire) {
            break;
        }
        if bytes.is_empty() {
            continue;
        }
        if let Err(e) = writer.write_all(&bytes).and_then(|_| writer.flush_end()) {
            crate::debug!("nusb bulk-out error: {e}");
            alive.store(false, Ordering::Release);
            break;
        }
    }
    alive.store(false, Ordering::Release);
    if let Ok(mut guard) = keepalive.lock() {
        guard.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerate_usb_runs_without_panic() {
        let res = enumerate_usb();
        assert!(res.is_ok(), "enumerate_usb errored: {:?}", res.err());
    }
}
