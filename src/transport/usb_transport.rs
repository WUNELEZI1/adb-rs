//! USB transport: talks to an ADB device over libusb (`rusb`).
//!
//! Why libusb (`rusb`) instead of calling the WinUSB/`SetupAPI` FFI by hand:
//! on a MediaTek device the kernel function driver for the ADB node *is*
//! WinUSB (`Service = WinUSB`), yet a manual `CreateFile` + `WinUsb_Initialize`
//! on the device-interface path returned `ERROR_INVALID_HANDLE` (6) — the
//! hand-rolled code was grabbing the wrong SetupAPI node. libusb's Windows
//! backend does the WinUSB enumeration / interface-claim correctly for exactly
//! this hardware class (it is what working pure-Rust adb clients such as
//! `cocool97/adb_client` use), so we delegate the fragile parts to it and keep
//! only the byte-stream bridge into the transport actor.

#[cfg(windows)]
mod imp {
    use anyhow::{Context as _, Result};
    use rusb::{
        constants::LIBUSB_CLASS_VENDOR_SPEC, Context, Device, DeviceDescriptor, DeviceHandle,
        Direction, TransferType, UsbContext,
    };
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tracing::{debug, warn};

    use crate::auth::AuthKey;
    use crate::transport::{spawn_connection, DeviceConnection, ADB_MAX_DATA_USB};

    /// ADB interface signature: vendor-specific class, ADB subclass, ADB protocol.
    const ADB_SUBCLASS: u8 = 0x42;
    const ADB_PROTOCOL: u8 = 0x01;

    /// A discovered ADB USB device (one per matching interface).
    pub struct UsbDevice {
        /// libusb device handle (clonable; reopened on connect).
        pub(crate) device: Device<Context>,
        /// Interface number of the ADB function.
        pub(crate) iface: u8,
        /// Bulk IN endpoint address (bit 0x80 set).
        pub(crate) bulk_in: u8,
        /// Bulk OUT endpoint address.
        pub(crate) bulk_out: u8,
        /// Max packet size of the bulk endpoints (for ZLP handling).
        pub(crate) max_packet_size: usize,
        pub serial: String,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    /// Owns the libusb device handle; releases the claimed interface and closes
    /// the handle exactly once when the last `Arc` clone is dropped.
    struct RusbHandle {
        handle: DeviceHandle<Context>,
        iface: u8,
    }

    impl Drop for RusbHandle {
        fn drop(&mut self) {
            // libusb releases claimed interfaces on close, but doing it
            // explicitly keeps the device in a clean state for the next probe.
            let _ = self.handle.release_interface(self.iface);
        }
    }

    /// Enumerate currently attached ADB USB devices.
    pub async fn enumerate_usb() -> Result<Vec<UsbDevice>> {
        let devices = tokio::task::spawn_blocking(enumerate_usb_sync)
            .await
            .map_err(|e| anyhow::anyhow!("USB enumeration task failed: {e}"))?;
        Ok(devices)
    }

    fn enumerate_usb_sync() -> Vec<UsbDevice> {
        let ctx = match Context::new() {
            Ok(c) => c,
            Err(e) => {
                warn!("USB: failed to create libusb context: {e:#}");
                return Vec::new();
            }
        };
        let devices = match ctx.devices() {
            Ok(d) => d,
            Err(e) => {
                warn!("USB: failed to enumerate devices: {e:#}");
                return Vec::new();
            }
        };

        let mut out = Vec::new();
        for device in devices.iter() {
            let des = match device.device_descriptor() {
                Ok(d) => d,
                Err(_) => continue,
            };
            // Locate the ADB interface and its bulk IN/OUT endpoints.
            let Some((iface, bulk_in, bulk_out, mps)) = find_adb_interface(&device, &des) else {
                continue;
            };
            // Open (without claiming) only to read the serial string. This does
            // not disturb the device and is safe even if another adb holds it.
            let serial = match device.open() {
                Ok(h) => read_serial(&h, &des).unwrap_or_default(),
                Err(_) => String::new(),
            };
            out.push(UsbDevice {
                device: device.clone(),
                iface,
                bulk_in,
                bulk_out,
                max_packet_size: mps,
                serial,
                vendor_id: des.vendor_id(),
                product_id: des.product_id(),
            });
        }
        if !out.is_empty() {
            debug!("enumerate_usb: found {} ADB interface(s)", out.len());
        }
        out
    }

    /// Walk the device's configurations/interfaces and return the first ADB
    /// interface's `(iface, bulk_in, bulk_out, max_packet_size)`.
    fn find_adb_interface(
        device: &Device<Context>,
        des: &DeviceDescriptor,
    ) -> Option<(u8, u8, u8, usize)> {
        for n in 0..des.num_configurations() {
            let config = device.config_descriptor(n).ok()?;
            for interface in config.interfaces() {
                for idesc in interface.descriptors() {
                    if idesc.class_code() == LIBUSB_CLASS_VENDOR_SPEC
                        && idesc.sub_class_code() == ADB_SUBCLASS
                        && idesc.protocol_code() == ADB_PROTOCOL
                    {
                        let mut bulk_in = 0u8;
                        let mut bulk_out = 0u8;
                        let mut mps = 0usize;
                        for ep in idesc.endpoint_descriptors() {
                            if ep.transfer_type() == TransferType::Bulk {
                                if ep.direction() == Direction::In {
                                    bulk_in = ep.address();
                                    mps = ep.max_packet_size() as usize;
                                } else {
                                    bulk_out = ep.address();
                                }
                            }
                        }
                        if bulk_in != 0 && bulk_out != 0 {
                            return Some((idesc.interface_number(), bulk_in, bulk_out, mps));
                        }
                    }
                }
            }
        }
        None
    }

    /// Read the device serial number from its string descriptor.
    fn read_serial(handle: &DeviceHandle<Context>, des: &DeviceDescriptor) -> Option<String> {
        handle
            .read_serial_number_string_ascii(des)
            .ok()
            .map(|s| s.trim().to_string())
    }

    /// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus
    /// the device's real serial number.
    pub async fn connect_usb(
        dev: &UsbDevice,
        auth: Arc<AuthKey>,
    ) -> Result<(DeviceConnection, String)> {
        let serial = dev.serial.clone();
        let device = dev.device.clone();
        let iface = dev.iface;
        let bulk_in = dev.bulk_in;
        let bulk_out = dev.bulk_out;
        let max_packet = dev.max_packet_size;

        // Open + claim on a blocking thread (libusb calls are synchronous).
        let shared = tokio::task::spawn_blocking(move || -> Result<Arc<RusbHandle>> {
            let handle = device.open().context("open USB device")?;
            #[cfg(not(windows))]
            {
                // On Linux the kernel usb-storage/usbfs driver owns the device;
                // detach it so we can claim the ADB interface.
                let _ = handle.set_auto_detach_kernel_driver(true);
                let _ = handle.detach_kernel_driver(iface);
            }
            handle
                .claim_interface(iface)
                .context("claim ADB interface (is another adb daemon holding the device?)")?;
            Ok(Arc::new(RusbHandle { handle, iface }))
        })
        .await
        .map_err(|e| anyhow::anyhow!("USB open task failed: {e}"))??;

        let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
        let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

        let reader_shared = shared.clone();
        std::thread::spawn(move || reader_loop(reader_shared, bulk_in, dev_tx));
        let writer_shared = shared.clone();
        std::thread::spawn(move || writer_loop(writer_shared, bulk_out, max_packet, to_dev_rx));

        let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
            .await
            .context("spawn transport actor")?;
        Ok((conn, serial))
    }

    /// Bulk-IN reader thread: pumps device → actor byte stream.
    fn reader_loop(shared: Arc<RusbHandle>, bulk_in: u8, dev_tx: mpsc::Sender<Vec<u8>>) {
        // Consecutive stalls before we clear the halt. A freshly-opened ADB
        // interface frequently stalls its bulk-IN pipe right after the first
        // writes (the device is still preparing its AUTH/CNXN response);
        // re-submitting alone is enough and harmless. Issuing
        // CLEAR_FEATURE(ENDPOINT_HALT) on a MediaTek device mid-initialization
        // can reset it off the bus ("device gone"), so we only clear after
        // sustained stalls.
        let mut stall_count = 0u32;
        loop {
            let mut buf = vec![0u8; ADB_MAX_DATA_USB as usize];
            match shared
                .handle
                .read_bulk(bulk_in, &mut buf, Duration::from_millis(1000))
            {
                Ok(n) => {
                    stall_count = 0;
                    if n == 0 {
                        // Zero-length / idle: briefly nap to avoid a busy-spin.
                        std::thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    buf.truncate(n);
                    debug!("usb bulk-in received {n} bytes");
                    if dev_tx.blocking_send(buf).is_err() {
                        break;
                    }
                }
                Err(rusb::Error::Timeout) => {
                    // Idle: no data arrived within the transfer timeout. Expected
                    // for a healthy but quiet pipe; resubmit immediately.
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(rusb::Error::NoDevice) | Err(rusb::Error::Io) => {
                    debug!("usb bulk-in: device gone");
                    break;
                }
                Err(rusb::Error::Pipe) => {
                    // Stall: keep re-submitting; only clear the halt after the
                    // stall persists, to avoid resetting the device.
                    stall_count += 1;
                    if stall_count > 50 {
                        debug!("usb bulk-in: sustained stall; clearing halt");
                        let _ = shared.handle.clear_halt(bulk_in);
                        stall_count = 0;
                    } else {
                        debug!("usb bulk-in: pipe error (stall #{stall_count}); resubmitting");
                    }
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(e) => {
                    debug!("usb bulk-in error {e}; resubmitting");
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
            }
        }
    }

    /// Bulk-OUT writer thread: pumps actor → device byte stream.
    fn writer_loop(
        shared: Arc<RusbHandle>,
        bulk_out: u8,
        max_packet: usize,
        mut to_dev_rx: mpsc::Receiver<Vec<u8>>,
    ) {
        while let Some(bytes) = to_dev_rx.blocking_recv() {
            if bytes.is_empty() {
                continue;
            }
            // A single ADB message may exceed one `write_bulk` transfer, so send
            // it in `max_packet`-sized chunks. ADB requires a zero-length packet
            // to terminate a transfer that is an exact multiple of the max
            // packet size, otherwise the device stalls waiting for more bytes.
            if let Err(e) = write_bulk_chunked(&shared.handle, bulk_out, &bytes, max_packet) {
                debug!("usb bulk-out error {e}; tearing down connection");
                return;
            }
            debug!("usb bulk-out wrote {} bytes", bytes.len());
        }
    }

    /// Write `data` to `addr` in `max_packet`-sized chunks, appending a ZLP when
    /// the total length is a non-zero multiple of `max_packet`.
    fn write_bulk_chunked(
        handle: &DeviceHandle<Context>,
        addr: u8,
        data: &[u8],
        max_packet: usize,
    ) -> Result<()> {
        let mps = max_packet.max(1);
        let mut offset = 0;
        let len = data.len();
        while offset < len {
            let end = (offset + mps).min(len);
            let written = handle.write_bulk(addr, &data[offset..end], Duration::from_millis(5000))?;
            offset += written;
        }
        if len > 0 && len % mps == 0 {
            handle.write_bulk(addr, &[], Duration::from_millis(5000))?;
        }
        Ok(())
    }

    /// Read-only smoke test for the libusb enumeration path. It walks the real
    /// device tree but opens nothing exclusively (serial reads only) and never
    /// performs a handshake, so it is safe with no device attached (it simply
    /// yields zero matches). Its only job is to prove enumeration does not panic.
    #[cfg(test)]
    mod tests {
        use super::enumerate_usb;
        #[tokio::test]
        async fn enumerate_usb_runs_without_panic() {
            let res = enumerate_usb().await;
            assert!(res.is_ok(), "enumerate_usb errored: {:?}", res.err());
        }
    }
}

#[cfg(windows)]
pub use imp::{connect_usb, enumerate_usb, UsbDevice};

/// Non-Windows stub (this project targets Windows; kept so the crate still
/// compiles elsewhere).
#[cfg(not(windows))]
mod imp {
    use anyhow::Result;
    use std::sync::Arc;

    use crate::auth::AuthKey;
    use crate::transport::DeviceConnection;

    pub struct UsbDevice {
        pub iface: u8,
        pub bulk_in: u8,
        pub bulk_out: u8,
        pub max_packet_size: usize,
        pub serial: String,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    pub async fn enumerate_usb() -> Result<Vec<UsbDevice>> {
        Ok(Vec::new())
    }

    pub async fn connect_usb(
        _dev: &UsbDevice,
        _auth: Arc<AuthKey>,
    ) -> Result<(DeviceConnection, String)> {
        anyhow::bail!("USB transport is only supported on Windows")
    }
}

#[cfg(not(windows))]
pub use imp::{connect_usb, enumerate_usb, UsbDevice};
