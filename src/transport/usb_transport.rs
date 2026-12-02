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

mod imp {
    use anyhow::{Context as _, Result};
    use rusb::{
        Context, Device, DeviceDescriptor, DeviceHandle, Direction, TransferType, UsbContext,
        constants::LIBUSB_CLASS_VENDOR_SPEC,
    };
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tracing::{debug, warn};

    use crate::auth::AuthKey;
    use crate::transport::{ADB_MAX_DATA_USB, DeviceConnection, spawn_connection};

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
        /// Max packet size of the bulk-IN endpoint (for read buffer sizing).
        pub(crate) max_packet_size: usize,
        /// Max packet size of the bulk-OUT endpoint (for ZLP handling).
        pub(crate) bulk_out_mps: usize,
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
            let Some((iface, bulk_in, bulk_out, mps_in, mps_out)) =
                find_adb_interface(&device, &des)
            else {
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
                max_packet_size: mps_in,
                bulk_out_mps: mps_out,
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
    /// interface's `(iface, bulk_in, bulk_out, mps_in, mps_out)`.
    fn find_adb_interface(
        device: &Device<Context>,
        des: &DeviceDescriptor,
    ) -> Option<(u8, u8, u8, usize, usize)> {
        for n in 0..des.num_configurations() {
            // A transient failure reading one configuration must not discard
            // the whole device — try the remaining configurations instead.
            let config = match device.config_descriptor(n) {
                Ok(c) => c,
                Err(_) => continue,
            };
            for interface in config.interfaces() {
                for idesc in interface.descriptors() {
                    if idesc.class_code() == LIBUSB_CLASS_VENDOR_SPEC
                        && idesc.sub_class_code() == ADB_SUBCLASS
                        && idesc.protocol_code() == ADB_PROTOCOL
                    {
                        let mut bulk_in = 0u8;
                        let mut bulk_out = 0u8;
                        let mut mps_in = 0usize;
                        let mut mps_out = 0usize;
                        for ep in idesc.endpoint_descriptors() {
                            if ep.transfer_type() == TransferType::Bulk {
                                if ep.direction() == Direction::In {
                                    bulk_in = ep.address();
                                    mps_in = ep.max_packet_size() as usize;
                                } else {
                                    bulk_out = ep.address();
                                    mps_out = ep.max_packet_size() as usize;
                                }
                            }
                        }
                        if bulk_in != 0 && bulk_out != 0 {
                            return Some((
                                idesc.interface_number(),
                                bulk_in,
                                bulk_out,
                                mps_in,
                                mps_out.max(mps_in),
                            ));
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
        let max_packet_out = dev.bulk_out_mps;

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
        std::thread::spawn(move || writer_loop(writer_shared, bulk_out, max_packet_out, to_dev_rx));

        let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
            .await
            .context("spawn transport actor")?;
        Ok((conn, serial))
    }

    /// Bulk-IN reader thread: pumps device → actor byte stream.
    fn reader_loop(shared: Arc<RusbHandle>, bulk_in: u8, dev_tx: mpsc::Sender<Vec<u8>>) {
        // In ADB-over-USB the device stalls its bulk-IN endpoint to signal "I
        // have no data for you right now" — this is normal protocol behaviour,
        // not an error. On Linux/Mac the endpoint stays *halted* on the host
        // controller until the host issues CLEAR_FEATURE(ENDPOINT_HALT); on
        // Windows/WinUSB a re-submitted IN request clears the halt automatically
        // (the stall is a per-transfer condition, not latched), so simply
        // re-reading is enough and is what works on the widest range of devices.
        //
        // CRITICAL (MediaTek composite devices, e.g. 0E8D:201C MI_01): on
        // Windows + WinUSB, libusb's explicit `clear_halt` is implemented as
        // `WinUsb_ResetPipe`, which makes the device firmware drop and re-enumerate
        // the interface (the PID flips 201C<->201D and the handle reports
        // NoDevice permanently). Official adb avoids this entirely: it never
        // calls clear_halt on stall — it just re-submits the IN request and lets
        // WinUSB clear the stall silently. We mirror that: on a stall we FIRST
        // re-submit without clearing; only if the stall persists past a threshold
        // do we fall back to an explicit clear_halt (which on well-behaved
        // devices is safe and is what Linux needs). This is the fix for
        // "official adb connects, adb-rs shows device gone" on MediaTek.
        const STALL_CLEAR_THRESHOLD: u32 = 5; // consecutive stalls before explicit clear_halt
        const NO_DEVICE_RETRIES: u32 = 50; // ~2.5s budget at 50ms back-off
        const NO_DEVICE_BACKOFF: Duration = Duration::from_millis(50);
        const STALL_RECOVER: Duration = Duration::from_millis(10);

        let mut buf = vec![0u8; ADB_MAX_DATA_USB as usize];
        let mut total: usize = 0;
        let mut stall_count: u32 = 0;
        loop {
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
                    total += n;
                    debug!("usb bulk-in received {n} bytes (total {total})");
                    if dev_tx.blocking_send(buf[..n].to_vec()).is_err() {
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
                    // On WinUSB a stall clear / pipe reset can briefly surface as
                    // NoDevice. Retry before bailing; only give up after the
                    // budget is exhausted (a genuine device removal).
                    let mut retries = NO_DEVICE_RETRIES;
                    let mut recovered = false;
                    while retries > 0 {
                        std::thread::sleep(NO_DEVICE_BACKOFF);
                        match shared.handle.read_bulk(
                            bulk_in,
                            &mut buf,
                            Duration::from_millis(1000),
                        ) {
                            Ok(n) => {
                                if n > 0 {
                                    total += n;
                                    debug!(
                                        "usb bulk-in recovered after transient gone: {n} bytes (total {total})"
                                    );
                                    if dev_tx.blocking_send(buf[..n].to_vec()).is_err() {
                                        return;
                                    }
                                    recovered = true;
                                    break;
                                }
                                // 0-length: device back but idle; keep polling.
                                continue;
                            }
                            Err(rusb::Error::Timeout) => {
                                // Device responsive again, just no data yet.
                                recovered = true;
                                break;
                            }
                            Err(rusb::Error::Pipe) => {
                                // Came back stalled; re-submit without clearing
                                // (see note above) to avoid the MediaTek reset.
                                stall_count = 0;
                                continue;
                            }
                            Err(rusb::Error::NoDevice) | Err(rusb::Error::Io) => {
                                retries -= 1;
                                continue;
                            }
                            Err(e) => {
                                debug!("usb bulk-in transient gone, error {e}; retrying");
                                retries -= 1;
                                continue;
                            }
                        }
                    }
                    if !recovered {
                        debug!(
                            "usb bulk-in: device gone permanently after {NO_DEVICE_RETRIES} retries (total {total} bytes received before drop)"
                        );
                        break;
                    }
                }
                Err(rusb::Error::Pipe) => {
                    // Stall: do NOT clear_halt immediately. On Windows/WinUSB a
                    // re-submitted IN request clears the stall automatically and
                    // avoids the MediaTek ResetPipe trap. Only after the stall
                    // persists past the threshold do we fall back to an explicit
                    // clear (needed on Linux; safe on well-behaved Windows hw).
                    stall_count += 1;
                    if stall_count >= STALL_CLEAR_THRESHOLD {
                        debug!("usb bulk-in: stalled {stall_count}x; clearing halt as fallback");
                        if let Err(e) = shared.handle.clear_halt(bulk_in) {
                            debug!("usb bulk-in: clear_halt returned {e}");
                        }
                        stall_count = 0;
                        std::thread::sleep(STALL_RECOVER);
                    } else {
                        debug!(
                            "usb bulk-in: stalled; re-submitting without clear (win {stall_count}/{STALL_CLEAR_THRESHOLD})"
                        );
                        std::thread::sleep(Duration::from_millis(1));
                    }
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
            let written =
                handle.write_bulk(addr, &data[offset..end], Duration::from_millis(5000))?;
            offset += written;
        }
        if len > 0 && len.is_multiple_of(mps) {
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

pub use imp::{UsbDevice, connect_usb, enumerate_usb};
