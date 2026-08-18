//! USB transport: opens an ADB USB interface by talking to WinUSB directly
//! (SetupAPI + `WinUsb_*`), bypassing `nusb`'s `claim_interface`.
//!
//! Why bypass nusb: on composite MediaTek devices (`VID_0E8D&PID_201X`) nusb's
//! Windows backend opens the *parent* composite node and then tries to resolve
//! the `MI_01` child PDO via `find_usbccgp_child`, which returns `None` →
//! `claim ADB interface 1: Interface not found`. `adb.exe` never hits this: it
//! enumerates `GUID_DEVINTERFACE_USB_DEVICE` and opens each `MI_xx` interface
//! node's own `\\.\` path with `CreateFile` + `WinUsb_Initialize`. That node
//! already *is* the ADB interface, so there is no claim / associated-interface
//! step. We mirror that approach here.
//!
//! The actor / handshake logic in `transport/mod.rs` is reused unchanged: this
//! module only bridges the raw byte stream into [`spawn_connection`].

#[cfg(windows)]
mod imp {
    use anyhow::{bail, Context, Result};
    use std::ffi::{c_void, OsString};
    use std::mem;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc;
    use tracing::debug;
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiDestroyDeviceInfoList,
        SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
    };
    use windows_sys::Win32::Devices::Usb::{
        GUID_DEVINTERFACE_USB_DEVICE, PIPE_TRANSFER_TIMEOUT, UsbdPipeTypeBulk, USB_DEVICE_DESCRIPTOR,
        USB_DEVICE_DESCRIPTOR_TYPE, USB_INTERFACE_DESCRIPTOR, USB_STRING_DESCRIPTOR_TYPE,
        WINUSB_INTERFACE_HANDLE, WINUSB_PIPE_INFORMATION, WinUsb_Free, WinUsb_GetDescriptor,
        WinUsb_Initialize, WinUsb_QueryInterfaceSettings, WinUsb_QueryPipe, WinUsb_ReadPipe,
        WinUsb_ResetPipe, WinUsb_SetPipePolicy, WinUsb_WritePipe,
    };
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::core::GUID;
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    use crate::auth::AuthKey;
    use crate::transport::{spawn_connection, DeviceConnection, ADB_MAX_DATA_USB};

    const ADB_CLASS: u8 = 255;
    const ADB_SUBCLASS: u8 = 66;

    /// Google's Android ADB interface GUID. The stock Google USB driver and
    /// most OEM drivers (e.g. MediaTek) register the *actual* ADB interface
    /// node — the `MI_xx` child of a composite device — under this GUID rather
    /// than the generic `GUID_DEVINTERFACE_USB_DEVICE`. Enumerating only the
    /// generic GUID therefore misses the interface on this hardware: it only
    /// yields the parent composite node, where `WinUsb_Initialize` fails
    /// (the parent is owned by `usbccgp`, not WinUSB).
    const GUID_ANDROID_ADB: GUID = GUID {
        data1: 0xF72FE0D4,
        data2: 0xCBCB,
        data3: 0x407D,
        data4: [0x88, 0x14, 0x9E, 0xD6, 0x73, 0xD0, 0xDD, 0x6B],
    };

    // Win32 error codes that mean the device is gone (teardown, not a stall).
    const ERROR_NO_SUCH_DEVICE: u32 = 433;
    const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;
    // `WinUsb_ReadPipe` returns this when the transfer timeout elapses with no
    // data. A healthy but idle pipe hits it constantly, so it is treated as
    // "resubmit" and never counted toward the stall/ResetPipe threshold.
    const ERROR_TIMEOUT: u32 = 1460;

    /// A discovered ADB USB device (one per matching `MI_xx` interface node).
    pub struct UsbDevice {
        /// `\\.\` device path of the `MI_xx` interface node (opened directly).
        pub(crate) device_path: String,
        /// Bulk IN pipe id (bit 0x80 set).
        pub(crate) bulk_in: u8,
        /// Bulk OUT pipe id.
        pub(crate) bulk_out: u8,
        pub serial: String,
        pub vendor_id: u16,
        pub product_id: u16,
    }

    /// Owns the WinUSB handle + file handle; frees them exactly once when the
    /// last `Arc` clone is dropped (both I/O threads hold a clone).
    struct WinusbHandle {
        handle: HANDLE,
        wu: WINUSB_INTERFACE_HANDLE,
    }

    // SAFETY: `WINUSB_INTERFACE_HANDLE`/`HANDLE` are raw pointers and are `!Send`
    // by default, but WinUSB serializes access per-pipe internally and we only
    // ever issue `ReadPipe` (bulk IN) and `WritePipe` (bulk OUT) on distinct
    // pipes from the two threads, so sharing them is sound.
    unsafe impl Send for WinusbHandle {}
    unsafe impl Sync for WinusbHandle {}

    impl Drop for WinusbHandle {
        fn drop(&mut self) {
            unsafe {
                if !self.wu.is_null() {
                    WinUsb_Free(self.wu);
                }
                if self.handle != INVALID_HANDLE_VALUE {
                    CloseHandle(self.handle);
                }
            }
        }
    }

    /// Enumerate currently attached ADB USB devices.
    pub async fn enumerate_usb() -> Result<Vec<UsbDevice>> {
        // SetupAPI/WinUSB calls are blocking; run them off the async runtime.
        let devices =
            tokio::task::spawn_blocking(enumerate_usb_sync)
                .await
                .map_err(|e| anyhow::anyhow!("USB enumeration task failed: {e}"))?;
        Ok(devices)
    }

    fn enumerate_usb_sync() -> Vec<UsbDevice> {
        let mut all = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // Enumerate both the generic WinUSB GUID and the Google Android ADB
        // GUID. The generic GUID only exposes the *parent* composite node (where
        // `WinUsb_Initialize` fails); the actual ADB `MI_xx` interface node on
        // hardware like MediaTek is registered under the Google GUID. Dedup by
        // device path so a node appearing under both GUIDs is opened once.
        for guid in [GUID_DEVINTERFACE_USB_DEVICE, GUID_ANDROID_ADB] {
            for dev in enumerate_guid_sync(guid) {
                if seen.insert(dev.device_path.clone()) {
                    all.push(dev);
                }
            }
        }
        // Prefer `MI_xx` interface children over the parent composite node, and
        // among those the highest MI index first — the ADB function on composite
        // MediaTek devices lives on the higher-numbered interface, while the
        // parent is owned by `usbccgp` and cannot be opened by WinUSB.
        all.sort_by(|a, b| mi_index(&b.device_path).cmp(&mi_index(&a.device_path)));
        if !all.is_empty() {
            debug!("enumerate_usb: found {} ADB interface(s)", all.len());
        }
        all
    }

    /// Extract the `MI_xx` index from a device path, or -1 for a parent node.
    pub(crate) fn mi_index(path: &str) -> i32 {
        let lower = path.to_ascii_lowercase();
        if let Some(pos) = lower.find("mi_") {
            let rest = &lower[pos + 3..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse().unwrap_or(-1)
        } else {
            -1
        }
    }

    /// Returns `true` the first time a device path is seen during USB
    /// enumeration, `false` on every later call. Enumeration runs from the
    /// hotplug monitor every few seconds; without this gate, `--debug` would
    /// reprint "open failed" / "class not ADB" for every non-ADB USB gadget on
    /// each tick and drown the log (the original "Ctrl-C won't stop the
    /// scrolling" complaint). We surface each path's outcome at most once (until
    /// process restart), keeping diagnostics useful without spamming.
    fn first_seen(path: &str) -> bool {
        static LOGGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        LOGGED
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock()
            .unwrap()
            .insert(path.to_string())
    }

    /// Enumerate ADB USB devices registered under a single device-interface GUID.
    fn enumerate_guid_sync(guid: GUID) -> Vec<UsbDevice> {
        let mut out = Vec::new();
        unsafe {
            let dev_info = SetupDiGetClassDevsW(
                &guid,
                std::ptr::null(),
                std::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            );
            if dev_info == INVALID_HANDLE_VALUE as HDEVINFO {
                return out;
            }

            let mut idx = 0u32;
            loop {
                let mut iface = SP_DEVICE_INTERFACE_DATA {
                    cbSize: mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    InterfaceClassGuid: mem::zeroed(),
                    Flags: 0,
                    Reserved: 0,
                };
                if SetupDiEnumDeviceInterfaces(dev_info, std::ptr::null(), &guid, idx, &mut iface) == 0
                {
                    // ERROR_NO_MORE_ITEMS — enumeration complete.
                    break;
                }
                idx += 1;

                // First call: learn the required detail buffer size in bytes.
                let mut needed: u32 = 0;
                SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface,
                    std::ptr::null_mut(),
                    0,
                    &mut needed,
                    std::ptr::null_mut(),
                );
                if needed == 0 {
                    continue;
                }

                // `SP_DEVICE_INTERFACE_DETAIL_DATA_W` is align-4 (u32 cbSize), so
                // back the buffer with `u32` to guarantee alignment.
                let mut buf: Vec<u32> = vec![0u32; (needed as usize / 4) + 2];
                let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                (*detail).cbSize = mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                if SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface,
                    detail,
                    needed,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) == 0
                {
                    continue;
                }

                // Read the null-terminated wide device path out of the struct.
                let p = (*detail).DevicePath.as_ptr();
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let path_w: Vec<u16> = std::slice::from_raw_parts(p, len).to_vec();
                let path = OsString::from_wide(&path_w).to_string_lossy().into_owned();
                let (vid, pid) = parse_vid_pid(&path);

                // Open this interface node directly and query its descriptor.
                // Non-ADB nodes (parent composite devices, unrelated WinUSB
                // gadgets) simply fail `WinUsb_Initialize`/`QueryInterfaceSettings`
                // and are skipped silently — enumerating them is expected, not an
                // error, so we don't log per-device noise on every refresh.
                let (handle, wu) = match open_device_sync(&path) {
                    Ok(h) => h,
                    Err(e) => {
                        if first_seen(&path) {
                            debug!("enumerate_usb: open {path} failed: {e:#}");
                        }
                        continue;
                    }
                };

                let mut desc = USB_INTERFACE_DESCRIPTOR {
                    bLength: 0,
                    bDescriptorType: 0,
                    bInterfaceNumber: 0,
                    bAlternateSetting: 0,
                    bNumEndpoints: 0,
                    bInterfaceClass: 0,
                    bInterfaceSubClass: 0,
                    bInterfaceProtocol: 0,
                    iInterface: 0,
                };
                if WinUsb_QueryInterfaceSettings(wu, 0, &mut desc) == 0 {
                    if first_seen(&path) {
                        debug!(
                            "enumerate_usb: QueryInterfaceSettings {path} failed ({})",
                            GetLastError()
                        );
                    }
                    WinUsb_Free(wu);
                    CloseHandle(handle);
                    continue;
                }
                if desc.bInterfaceClass != ADB_CLASS || desc.bInterfaceSubClass != ADB_SUBCLASS {
                    if first_seen(&path) {
                        debug!(
                            "enumerate_usb: {} class={:#x} sub={:#x} (not ADB)",
                            path, desc.bInterfaceClass, desc.bInterfaceSubClass
                        );
                    }
                    WinUsb_Free(wu);
                    CloseHandle(handle);
                    continue;
                }

                let (mut bulk_in, mut bulk_out) = (0u8, 0u8);
                for pi in 0..desc.bNumEndpoints {
                    let mut pipe = WINUSB_PIPE_INFORMATION {
                        PipeType: 0,
                        PipeId: 0,
                        MaximumPacketSize: 0,
                        Interval: 0,
                    };
                    if WinUsb_QueryPipe(wu, 0, pi, &mut pipe) == 0 {
                        continue;
                    }
                    if pipe.PipeType == UsbdPipeTypeBulk {
                        if (pipe.PipeId & 0x80) != 0 {
                            bulk_in = pipe.PipeId;
                        } else {
                            bulk_out = pipe.PipeId;
                        }
                    }
                }

                let serial = if bulk_in != 0 && bulk_out != 0 {
                    read_serial(wu)
                } else {
                    String::new()
                };

                if bulk_in != 0 && bulk_out != 0 {
                    if first_seen(&path) {
                        debug!(
                            "enumerate_usb: ADB iface vid={:04x} pid={:04x} in={:#04x} out={:#04x} serial={:?}",
                            vid, pid, bulk_in, bulk_out, serial
                        );
                    }
                    out.push(UsbDevice {
                        device_path: path,
                        bulk_in,
                        bulk_out,
                        serial,
                        vendor_id: vid,
                        product_id: pid,
                    });
                }

                WinUsb_Free(wu);
                CloseHandle(handle);
            }

            SetupDiDestroyDeviceInfoList(dev_info);
        }
        out
    }

    /// Open a `MI_xx` interface node by its `\\.\` device path and initialize WinUSB.
    fn open_device_sync(path: &str) -> Result<(HANDLE, WINUSB_INTERFACE_HANDLE)> {
        let cpath: Vec<u16> = OsStrExt::encode_wide(std::ffi::OsStr::new(path))
            .chain(std::iter::once(0u16))
            .collect();
        let h = unsafe {
            CreateFileW(
                cpath.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null::<SECURITY_ATTRIBUTES>(),
                OPEN_EXISTING,
                0,
                0 as HANDLE,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            bail!("open USB device {} failed (error {})", path, unsafe { GetLastError() });
        }
        let mut wu: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if unsafe { WinUsb_Initialize(h, &mut wu) } == 0 {
            let e = unsafe { GetLastError() };
            unsafe { CloseHandle(h) };
            bail!("WinUsb_Initialize failed (error {e})");
        }
        Ok((h, wu))
    }

    /// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus
    /// the device's real serial number.
    pub async fn connect_usb(
        dev: &UsbDevice,
        auth: Arc<AuthKey>,
    ) -> Result<(DeviceConnection, String)> {
        let serial = dev.serial.clone();
        let path = dev.device_path.clone();
        // Open the device on a blocking thread, then wrap the raw handles in an
        // `Arc<WinusbHandle>` (which we assert is `Send`) so the result can cross
        // the thread boundary that `spawn_blocking` requires. Raw pointers alone
        // are `!Send`, hence the newtype + `unsafe impl Send`.
        let shared = tokio::task::spawn_blocking(move || -> Result<Arc<WinusbHandle>> {
            let (handle, wu) = open_device_sync(&path)?;
            Ok(Arc::new(WinusbHandle { handle, wu }))
        })
        .await
        .map_err(|e| anyhow::anyhow!("USB open task failed: {e}"))??;

        set_pipe_timeout(shared.wu, dev.bulk_in, 5_000);
        set_pipe_timeout(shared.wu, dev.bulk_out, 5_000);

        // Copy the pipe ids out before spawning the I/O threads: a `move`
        // closure reading `dev.bulk_in`/`dev.bulk_out` would capture the
        // `&UsbDevice` reference, which cannot satisfy the `std::thread`
        // `'static` bound. `u8` is `Copy`, so these locals are independent.
        let bulk_in = dev.bulk_in;
        let bulk_out = dev.bulk_out;
        let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
        let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

        let reader_shared = shared.clone();
        std::thread::spawn(move || reader_loop(reader_shared, bulk_in, dev_tx));
        let writer_shared = shared.clone();
        std::thread::spawn(move || writer_loop(writer_shared, bulk_out, to_dev_rx));

        let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
            .await
            .context("spawn transport actor")?;
        Ok((conn, serial))
    }

    /// Bulk-IN reader thread: pumps device → actor byte stream.
    fn reader_loop(shared: Arc<WinusbHandle>, bulk_in: u8, dev_tx: mpsc::Sender<Vec<u8>>) {
        let mut consecutive_stalls: u32 = 0;
        loop {
            let mut buf = vec![0u8; ADB_MAX_DATA_USB as usize];
            let mut got: u32 = 0;
            let r = unsafe {
                WinUsb_ReadPipe(
                    shared.wu,
                    bulk_in,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut got,
                    std::ptr::null::<OVERLAPPED>(),
                )
            };
            if r == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_NO_SUCH_DEVICE || err == ERROR_DEVICE_NOT_CONNECTED {
                    debug!("usb bulk-in: device gone (err {err})");
                    break;
                }
                if err == ERROR_TIMEOUT {
                    // Idle: no data arrived within the transfer timeout. This is
                    // expected for a healthy but quiet pipe, so just resubmit and
                    // do NOT count it toward the stall/ResetPipe threshold.
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                // Stall / transient: resubmit. Only reset the pipe as a last resort
                // after many consecutive stalls — on the MediaTek device a *first*
                // stall right after CNXN is benign ("pipe not ready") and ResetPipe
                // here drops the link.
                consecutive_stalls += 1;
                if consecutive_stalls % 200 == 0 {
                    debug!(
                        "usb bulk-in persistently stalled ({}); resetting pipe as last resort",
                        consecutive_stalls
                    );
                    unsafe { WinUsb_ResetPipe(shared.wu, bulk_in) };
                } else {
                    debug!("usb bulk-in error {err}; resubmitting");
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            consecutive_stalls = 0;
            let n = got as usize;
            if n == 0 {
                // Zero-length packet: resubmit after a short nap to avoid a
                // busy-spin (a ZLP is rare on ADB bulk-IN but possible).
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            buf.truncate(n);
            debug!("usb bulk-in received {n} bytes");
            if dev_tx.blocking_send(buf).is_err() {
                break;
            }
        }
    }

    /// Bulk-OUT writer thread: pumps actor → device byte stream.
    fn writer_loop(shared: Arc<WinusbHandle>, bulk_out: u8, mut to_dev_rx: mpsc::Receiver<Vec<u8>>) {
        loop {
            let bytes = match to_dev_rx.blocking_recv() {
                Some(b) => b,
                None => break,
            };
            if bytes.is_empty() {
                continue;
            }
            // A single ADB message may exceed one `WinUsb_WritePipe` transfer, so
            // advance by the number of bytes actually accepted and keep sending
            // the remainder. On ANY write error we stop: a bulk-OUT that times out
            // or stalls may have already transferred part of the buffer, so
            // resubmitting the whole thing would duplicate bytes on the device and
            // corrupt the ADB stream. Tearing the thread down lets the actor detect
            // the dead link and `refresh_usb` re-probe — matching adb's own
            // "transfer error → reconnect" model.
            let mut offset = 0;
            loop {
                let remain = &bytes[offset..];
                let mut got: u32 = 0;
                let r = unsafe {
                    WinUsb_WritePipe(
                        shared.wu,
                        bulk_out,
                        remain.as_ptr(),
                        remain.len() as u32,
                        &mut got,
                        std::ptr::null::<OVERLAPPED>(),
                    )
                };
                if r == 0 {
                    let err = unsafe { GetLastError() };
                    debug!("usb bulk-out error {err}; tearing down connection");
                    return;
                }
                if got == 0 {
                    // Success with zero bytes for a non-empty remainder is not a
                    // valid forward progress condition — bail to avoid a loop.
                    debug!("usb bulk-out wrote 0 bytes unexpectedly; tearing down");
                    return;
                }
                offset += got as usize;
                if offset >= bytes.len() {
                    break;
                }
            }
            debug!("usb bulk-out wrote {} bytes", bytes.len());
        }
    }

    /// Set a blocking transfer timeout (ms) on a pipe so idle reads don't hang forever.
    fn set_pipe_timeout(wu: WINUSB_INTERFACE_HANDLE, pipe: u8, ms: u32) {
        unsafe {
            WinUsb_SetPipePolicy(
                wu,
                pipe,
                PIPE_TRANSFER_TIMEOUT,
                mem::size_of::<u32>() as u32,
                &ms as *const u32 as *const c_void,
            );
        }
    }

    /// Read the device serial number from its USB string descriptor (index 0 of
    /// the device descriptor). Tries the device's supported language IDs.
    fn read_serial(wu: WINUSB_INTERFACE_HANDLE) -> String {
        unsafe {
            let mut devdesc = USB_DEVICE_DESCRIPTOR {
                bLength: 0,
                bDescriptorType: 0,
                bcdUSB: 0,
                bDeviceClass: 0,
                bDeviceSubClass: 0,
                bDeviceProtocol: 0,
                bMaxPacketSize0: 0,
                idVendor: 0,
                idProduct: 0,
                bcdDevice: 0,
                iManufacturer: 0,
                iProduct: 0,
                iSerialNumber: 0,
                bNumConfigurations: 0,
            };
            let mut got: u32 = 0;
            if WinUsb_GetDescriptor(
                wu,
                USB_DEVICE_DESCRIPTOR_TYPE as u8,
                0,
                0,
                &mut devdesc as *mut _ as *mut u8,
                mem::size_of::<USB_DEVICE_DESCRIPTOR>() as u32,
                &mut got,
            ) == 0
            {
                return String::new();
            }
            let idx = devdesc.iSerialNumber;
            if idx == 0 {
                return String::new();
            }

            // Collect supported language IDs from string descriptor index 0.
            let mut langbuf = [0u8; 64];
            let mut langgot: u32 = 0;
            let mut langs: Vec<u16> = Vec::new();
            if WinUsb_GetDescriptor(
                wu,
                USB_STRING_DESCRIPTOR_TYPE as u8,
                0,
                0,
                langbuf.as_mut_ptr(),
                langbuf.len() as u32,
                &mut langgot,
            ) == 0
            {
                langs.push(0x0409);
            } else {
                let n = ((langgot as usize).saturating_sub(2)) / 2;
                for i in 0..n {
                    langs.push(u16::from_le_bytes([langbuf[2 + 2 * i], langbuf[3 + 2 * i]]));
                }
                if langs.is_empty() {
                    langs.push(0x0409);
                }
            }

            for lang in langs {
                let mut sbuf = [0u8; 256];
                let mut sgot: u32 = 0;
                if WinUsb_GetDescriptor(
                    wu,
                    USB_STRING_DESCRIPTOR_TYPE as u8,
                    idx,
                    lang,
                    sbuf.as_mut_ptr(),
                    sbuf.len() as u32,
                    &mut sgot,
                ) == 0
                {
                    continue;
                }
                if sgot < 2 {
                    continue;
                }
                let nchars = ((sgot as usize) - 2) / 2;
                let utf16: Vec<u16> = (0..nchars)
                    .map(|i| u16::from_le_bytes([sbuf[2 + 2 * i], sbuf[3 + 2 * i]]))
                    .collect();
                let s = String::from_utf16_lossy(&utf16).trim().to_string();
                if !s.is_empty() {
                    return s;
                }
            }
            String::new()
        }
    }

    /// Parse `vid_` / `pid_` from a device path like `\\?\usb#vid_0e8d&pid_201c#...`.
    fn parse_vid_pid(path: &str) -> (u16, u16) {
        let vid = path
            .split("vid_")
            .nth(1)
            .and_then(|s| s.get(..4))
            .and_then(|h| u16::from_str_radix(h, 16).ok())
            .unwrap_or(0);
        let pid = path
            .split("pid_")
            .nth(1)
            .and_then(|s| s.get(..4))
            .and_then(|h| u16::from_str_radix(h, 16).ok())
            .unwrap_or(0);
        (vid, pid)
    }

    /// Read-only smoke test for the SetupAPI/WinUSB enumeration path. It walks
    /// the real device tree on Windows but opens nothing exclusively and never
    /// performs a handshake, so it is safe with no device attached (the test
    /// phone is normally in MTP mode here, which simply yields zero matches).
    /// Its only job is to prove the FFI buffer handling does not panic.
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
#[cfg(windows)]
pub(crate) use imp::mi_index;

/// Non-Windows stub (this project targets Windows; kept so the crate still
/// compiles elsewhere).
#[cfg(not(windows))]
mod imp {
    use anyhow::Result;
    use std::sync::Arc;

    use crate::auth::AuthKey;
    use crate::transport::DeviceConnection;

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
        anyhow::bail!("USB transport is only supported on Windows")
    }

    pub(crate) fn mi_index(_path: &str) -> i32 {
        -1
    }
}

#[cfg(not(windows))]
pub use imp::{connect_usb, enumerate_usb, UsbDevice};
#[cfg(not(windows))]
pub(crate) use imp::mi_index;
