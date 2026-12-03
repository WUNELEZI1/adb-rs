//! USB transport: talks to an ADB device over WinUSB.
//!
//! Windows-only by design: the device interface is enumerated with SetupAPI and
//! driven through WinUSB (`winusb.dll`) using our own FFI declarations in
//! [`crate::winapi`] — no `libusb`, no `AdbWinApi.dll`, no third-party crate.
//!
//! Non-Windows builds get a compile-only stub (enumeration returns an empty
//! list) so the pure protocol/i18n logic can still be unit-tested in CI.
//! Windows is the only supported target.

#[cfg(windows)]
mod imp {
    use anyhow::{Context as _, Result, bail};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tracing::{debug, warn};

    use crate::auth::AuthKey;
    use crate::transport::{ADB_MAX_DATA_USB, DeviceConnection, spawn_connection};
    use crate::winapi::{
        CM_Get_DevNode_PropertyW, CloseHandle, CreateFileW, DEVPROPKEY, DIGCF_DEVICEINTERFACE,
        DIGCF_PRESENT, FALSE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ, GENERIC_WRITE, GUID,
        GUID_DEVINTERFACE_USB_DEVICE, GetLastError, HANDLE, INVALID_HANDLE_VALUE, OPEN_EXISTING,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, TRUE, USB_INTERFACE_DESCRIPTOR, WINUSB_INTERFACE_HANDLE,
        WINUSB_PIPE_INFORMATION, WinUsb_AbortPipe, WinUsb_Free, WinUsb_Initialize,
        WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_ReadPipe, WinUsb_ResetPipe,
        WinUsb_SetPipePolicy, WinUsb_WritePipe,
    };

    /// ADB interface signature: vendor-specific class, ADB subclass, ADB protocol.
    const ADB_SUBCLASS: u8 = 0x42;
    const ADB_PROTOCOL: u8 = 0x01;
    /// `UsbdPipeTypeBulk`.
    const USBD_PIPE_TYPE_BULK: i32 = 2;

    /// WinUSB pipe policy: transfer timeout in milliseconds.
    const PIPE_TRANSFER_TIMEOUT: u32 = 0x03;
    const READ_TIMEOUT_MS: u32 = 1000;
    const WRITE_TIMEOUT_MS: u32 = 5000;

    /// Win32 error codes we care about.
    const ERROR_INVALID_HANDLE: u32 = 6;
    const ERROR_GEN_FAILURE: u32 = 31;
    const ERROR_NOT_CONNECTED: u32 = 1167;
    const ERROR_SEM_TIMEOUT: u32 = 121;

    /// `DEVPKEY_Device_SerialNumber`: {a45c254e-df1c-4efd-8020-67d146a850e0}, pid 19.
    const DEVPKEY_SERIAL: DEVPROPKEY = DEVPROPKEY {
        fmtid: GUID {
            data1: 0xa45c_254e,
            data2: 0xdf1c,
            data3: 0x4efd,
            data4: [0x80, 0x20, 0x67, 0xd1, 0x46, 0xa8, 0x50, 0xe0],
        },
        pid: 19,
    };

    /// A discovered ADB USB device (one per matching interface).
    #[derive(Clone)]
    pub struct UsbDevice {
        /// Device interface path (`\\?\usb#vid_...&mi_01#...`).
        pub(crate) device_name: String,
        /// Device node instance (for property queries).
        pub(crate) devinst: u32,
        pub(crate) bulk_in: u8,
        pub(crate) bulk_out: u8,
        /// Max packet size of the bulk-IN endpoint (read buffer sizing).
        pub(crate) max_packet_size: usize,
        /// Max packet size of the bulk-OUT endpoint (ZLP handling).
        pub(crate) bulk_out_mps: usize,
        pub serial: String,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    /// Owns the WinUSB interface + file handle; tears both down exactly once.
    struct WinUsbHandle {
        device: HANDLE,
        winusb: WINUSB_INTERFACE_HANDLE,
        bulk_in: u8,
        bulk_out: u8,
    }

    // The handle pair is used from the reader and writer threads; WinUSB
    // operations are thread-safe for distinct pipes.
    unsafe impl Send for WinUsbHandle {}
    unsafe impl Sync for WinUsbHandle {}

    impl Drop for WinUsbHandle {
        fn drop(&mut self) {
            // Abort pending transfers first: otherwise WinUsb_Free can block
            // until the in-flight 1s read timeout elapses.
            unsafe {
                WinUsb_AbortPipe(self.winusb, self.bulk_in);
                WinUsb_AbortPipe(self.winusb, self.bulk_out);
                WinUsb_Free(self.winusb);
                CloseHandle(self.device);
            }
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
        let mut out = Vec::new();
        for (path, devinst) in unsafe { collect_interface_paths() } {
            let (vid, pid) = parse_vid_pid(&path).unwrap_or((0, 0));
            if vid == 0 {
                continue;
            }
            let Some((bulk_in, bulk_out, mps_in, mps_out)) =
                (unsafe { probe_adb_interface(&path) })
            else {
                continue;
            };
            let serial = unsafe { read_serial(devinst) }
                .or_else(|| path.rsplit('#').next().map(|s| s.to_string()))
                .unwrap_or_default();
            out.push(UsbDevice {
                device_name: path,
                devinst,
                bulk_in,
                bulk_out,
                max_packet_size: mps_in,
                bulk_out_mps: mps_out.max(mps_in),
                serial,
                vendor_id: vid,
                product_id: pid,
            });
        }
        if !out.is_empty() {
            debug!("enumerate_usb: found {} ADB interface(s)", out.len());
        }
        out
    }

    /// Enumerate every USB device interface (one per composite function).
    unsafe fn collect_interface_paths() -> Vec<(String, u32)> {
        let mut out = Vec::new();
        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_USB_DEVICE,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        if dev_info == -1 {
            warn!("SetupDiGetClassDevsW failed: error {}", unsafe {
                GetLastError()
            });
            return out;
        }

        let mut index = 0u32;
        loop {
            let mut iface: SP_DEVICE_INTERFACE_DATA = unsafe { std::mem::zeroed() };
            iface.cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(
                    dev_info,
                    std::ptr::null(),
                    &GUID_DEVINTERFACE_USB_DEVICE,
                    index,
                    &mut iface,
                )
            };
            if ok == FALSE {
                break;
            }
            index += 1;

            let mut required = 0u32;
            unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface,
                    std::ptr::null_mut(),
                    0,
                    &mut required,
                    std::ptr::null_mut(),
                );
            }
            if required == 0 {
                continue;
            }

            let mut buf = vec![0u8; required as usize];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            unsafe {
                (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            }
            let mut devinfo: SP_DEVINFO_DATA = unsafe { std::mem::zeroed() };
            devinfo.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            let ok = unsafe {
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface,
                    detail,
                    required,
                    std::ptr::null_mut(),
                    &mut devinfo,
                )
            };
            if ok == FALSE {
                continue;
            }
            let path = unsafe { read_interface_path(detail) };
            out.push((path, devinfo.DevInst));
        }

        unsafe { SetupDiDestroyDeviceInfoList(dev_info) };
        out
    }

    /// Device path is a NUL-terminated UTF-16 string right after `cbSize`.
    unsafe fn read_interface_path(detail: *const SP_DEVICE_INTERFACE_DETAIL_DATA_W) -> String {
        let p = unsafe { (detail as *const u8).add(4) as *const u16 };
        let mut len = 0usize;
        while unsafe { std::ptr::read_unaligned(p.add(len)) } != 0 {
            len += 1;
        }
        let w = unsafe { std::slice::from_raw_parts(p, len) };
        String::from_utf16_lossy(w)
    }

    /// `...vid_18d1&pid_4ee7&mi_01...` → (0x18d1, 0x4ee7).
    fn parse_vid_pid(path: &str) -> Option<(u16, u16)> {
        let low = path.to_ascii_lowercase();
        let vid = low.split("vid_").nth(1)?.get(..4)?;
        let pid = low.split("pid_").nth(1)?.get(..4)?;
        Some((
            u16::from_str_radix(vid, 16).ok()?,
            u16::from_str_radix(pid, 16).ok()?,
        ))
    }

    /// Try to open the interface and check whether it is ADB (FF/42/01).
    unsafe fn probe_adb_interface(path: &str) -> Option<(u8, u8, usize, usize)> {
        let device = unsafe { open_device(path) };
        if device == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut winusb: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if unsafe { WinUsb_Initialize(device, &mut winusb) } != TRUE {
            unsafe { CloseHandle(device) };
            return None;
        }

        let result = unsafe { probe_open_handle(winusb) };
        unsafe {
            WinUsb_Free(winusb);
            CloseHandle(device);
        }
        result
    }

    unsafe fn probe_open_handle(winusb: WINUSB_INTERFACE_HANDLE) -> Option<(u8, u8, usize, usize)> {
        let mut desc: USB_INTERFACE_DESCRIPTOR = unsafe { std::mem::zeroed() };
        if unsafe { WinUsb_QueryInterfaceSettings(winusb, 0, &mut desc) } != TRUE {
            return None;
        }
        if desc.bInterfaceClass != 0xFF
            || desc.bInterfaceSubClass != ADB_SUBCLASS
            || desc.bInterfaceProtocol != ADB_PROTOCOL
        {
            return None;
        }

        let mut bulk_in = 0u8;
        let mut bulk_out = 0u8;
        let mut mps_in = 0usize;
        let mut mps_out = 0usize;
        for i in 0..desc.bNumEndpoints {
            let mut pipe: WINUSB_PIPE_INFORMATION = unsafe { std::mem::zeroed() };
            if unsafe { WinUsb_QueryPipe(winusb, 0, i, &mut pipe) } != TRUE {
                continue;
            }
            if pipe.PipeType != USBD_PIPE_TYPE_BULK {
                continue;
            }
            if pipe.PipeId & 0x80 != 0 {
                bulk_in = pipe.PipeId;
                mps_in = pipe.MaximumPacketSize as usize;
            } else {
                bulk_out = pipe.PipeId;
                mps_out = pipe.MaximumPacketSize as usize;
            }
        }
        if bulk_in == 0 || bulk_out == 0 {
            return None;
        }
        Some((bulk_in, bulk_out, mps_in, mps_out))
    }

    unsafe fn open_device(path: &str) -> HANDLE {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        }
    }

    /// `DEVPKEY_Device_SerialNumber` on the device node (UTF-16).
    unsafe fn read_serial(devinst: u32) -> Option<String> {
        let mut buf = vec![0u16; 256];
        let mut len: u32 = (buf.len() * 2) as u32;
        let mut prop_type: u32 = 0;
        let ret = unsafe {
            CM_Get_DevNode_PropertyW(
                devinst,
                &DEVPKEY_SERIAL,
                &mut prop_type,
                buf.as_mut_ptr() as *mut u8,
                &mut len,
                0,
            )
        };
        if ret != 0 || len < 2 {
            return None;
        }
        let wlen = (len as usize / 2) - 1;
        let s = String::from_utf16_lossy(&buf[..wlen]).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    /// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus
    /// the device's serial number.
    pub async fn connect_usb(
        dev: &UsbDevice,
        auth: Arc<AuthKey>,
    ) -> Result<(DeviceConnection, String)> {
        let serial = dev.serial.clone();
        let path = dev.device_name.clone();
        let bulk_in = dev.bulk_in;
        let bulk_out = dev.bulk_out;
        let max_packet_out = dev.bulk_out_mps;

        // Open + initialize on a blocking thread (WinUSB calls are synchronous).
        let shared = tokio::task::spawn_blocking(move || -> Result<Arc<WinUsbHandle>> {
            let device = unsafe { open_device(&path) };
            if device == INVALID_HANDLE_VALUE {
                bail!(
                    "open USB device failed (error {}) — is another adb daemon holding it?",
                    unsafe { GetLastError() }
                );
            }
            let mut winusb: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
            if unsafe { WinUsb_Initialize(device, &mut winusb) } != TRUE {
                let err = unsafe { GetLastError() };
                unsafe { CloseHandle(device) };
                bail!("WinUsb_Initialize failed (error {err})");
            }
            // Bound every read so the reader thread stays responsive to drop.
            let timeout = READ_TIMEOUT_MS;
            unsafe {
                WinUsb_SetPipePolicy(
                    winusb,
                    bulk_in,
                    PIPE_TRANSFER_TIMEOUT,
                    std::mem::size_of::<u32>() as u32,
                    &timeout as *const u32 as *const core::ffi::c_void,
                );
            }
            Ok(Arc::new(WinUsbHandle {
                device,
                winusb,
                bulk_in,
                bulk_out,
            }))
        })
        .await
        .map_err(|e| anyhow::anyhow!("USB open task failed: {e}"))??;

        let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
        let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

        let reader_shared = shared.clone();
        std::thread::spawn(move || reader_loop(reader_shared, dev_tx));
        let writer_shared = shared.clone();
        std::thread::spawn(move || {
            writer_loop(writer_shared, max_packet_out, to_dev_rx);
        });

        let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
            .await
            .context("spawn transport actor")?;
        Ok((conn, serial))
    }

    /// Bulk-IN reader thread: pumps device → actor byte stream.
    ///
    /// ADB devices stall bulk-IN to mean "no data right now" — that is normal.
    /// WinUSB clears the stall on the *next* IN request, so we simply re-submit;
    /// only after repeated stalls do we issue `WinUsb_ResetPipe` as a fallback
    /// (an unconditional reset makes some MediaTek firmware re-enumerate).
    fn reader_loop(shared: Arc<WinUsbHandle>, dev_tx: mpsc::Sender<Vec<u8>>) {
        const STALL_CLEAR_THRESHOLD: u32 = 5;
        const GONE_RETRIES: u32 = 50;
        const GONE_BACKOFF: Duration = Duration::from_millis(50);

        let mut buf = vec![0u8; ADB_MAX_DATA_USB as usize];
        let mut stall_count = 0u32;
        let mut gone = 0u32;

        loop {
            let mut transferred = 0u32;
            let ok = unsafe {
                WinUsb_ReadPipe(
                    shared.winusb,
                    shared.bulk_in,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut transferred,
                    std::ptr::null(),
                )
            };
            if ok == TRUE {
                stall_count = 0;
                gone = 0;
                if transferred == 0 {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                if dev_tx
                    .blocking_send(buf[..transferred as usize].to_vec())
                    .is_err()
                {
                    break;
                }
                continue;
            }

            let err = unsafe { GetLastError() };
            match err {
                // Idle pipe: expected, just re-submit.
                ERROR_SEM_TIMEOUT => {}
                // Stall: re-submit first; reset only if it persists.
                ERROR_GEN_FAILURE => {
                    stall_count += 1;
                    if stall_count >= STALL_CLEAR_THRESHOLD {
                        debug!("usb bulk-in: stalled {stall_count}x; resetting pipe");
                        unsafe { WinUsb_ResetPipe(shared.winusb, shared.bulk_in) };
                        stall_count = 0;
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                // Device vanishing (unplug / mode switch): retry briefly.
                ERROR_NOT_CONNECTED | ERROR_INVALID_HANDLE => {
                    gone += 1;
                    if gone >= GONE_RETRIES {
                        debug!("usb bulk-in: device gone after {gone} retries");
                        break;
                    }
                    std::thread::sleep(GONE_BACKOFF);
                }
                other => {
                    debug!("usb bulk-in error {other}; retrying");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// Bulk-OUT writer thread: pumps actor → device byte stream.
    fn writer_loop(
        shared: Arc<WinUsbHandle>,
        max_packet: usize,
        mut to_dev_rx: mpsc::Receiver<Vec<u8>>,
    ) {
        while let Some(bytes) = to_dev_rx.blocking_recv() {
            if bytes.is_empty() {
                continue;
            }
            if let Err(e) = write_bulk_chunked(&shared, max_packet, &bytes) {
                debug!("usb bulk-out error {e}; tearing down connection");
                return;
            }
        }
    }

    /// Write `data` in `max_packet`-sized chunks, appending a ZLP when the total
    /// length is a non-zero multiple of `max_packet` (ADB requirement).
    fn write_bulk_chunked(shared: &WinUsbHandle, max_packet: usize, data: &[u8]) -> Result<()> {
        let mps = max_packet.max(1);
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + mps).min(data.len());
            let chunk = &data[offset..end];
            let mut written = 0u32;
            let ok = unsafe {
                WinUsb_WritePipe(
                    shared.winusb,
                    shared.bulk_out,
                    chunk.as_ptr(),
                    chunk.len() as u32,
                    &mut written,
                    std::ptr::null(),
                )
            };
            if ok != TRUE {
                bail!("WinUsb_WritePipe failed (error {})", unsafe {
                    GetLastError()
                });
            }
            offset += written.max(1) as usize;
        }
        if !data.is_empty() && data.len().is_multiple_of(mps) {
            let mut written = 0u32;
            let ok = unsafe {
                WinUsb_WritePipe(
                    shared.winusb,
                    shared.bulk_out,
                    std::ptr::null(),
                    0,
                    &mut written,
                    std::ptr::null(),
                )
            };
            if ok != TRUE {
                bail!("WinUsb_WritePipe(ZLP) failed (error {})", unsafe {
                    GetLastError()
                });
            }
        }
        Ok(())
    }

    /// Read-only smoke test for the enumeration path; safe with no device.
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

#[cfg(not(windows))]
mod imp {
    //! Compile-only stub: Windows is the only supported target. Enumeration is
    //! empty and connecting reports a clear error, so protocol/i18n unit tests
    //! still run on a Linux dev box.

    use anyhow::{Result, bail};
    use std::sync::Arc;

    use crate::auth::AuthKey;
    use crate::transport::DeviceConnection;

    #[derive(Clone)]
    pub struct UsbDevice {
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
        bail!("USB transport is only available on Windows builds")
    }
}

pub use imp::{UsbDevice, connect_usb, enumerate_usb};
