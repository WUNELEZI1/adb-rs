//! Windows WinUSB ADB transport: interface enumeration, descriptor probing and
//! device identity. Bulk I/O and the connection actor live in [`io`].

use crate::error::{Context as _, Result};
use crate::runtime::mpsc;
use std::sync::Arc;
use std::time::Duration;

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
    /// Set once either pump detects a dead device; the other pump exits promptly.
    alive: std::sync::atomic::AtomicBool,
}

// The handle pair is used from the reader and writer threads; WinUSB
// operations are thread-safe for distinct pipes.
unsafe impl Send for WinUsbHandle {}
unsafe impl Sync for WinUsbHandle {}

impl WinUsbHandle {
    fn is_alive(&self) -> bool {
        self.alive.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Mark the transport dead and abort both pipes so the sibling pump cannot hang.
    fn mark_dead(&self) {
        self.alive
            .store(false, std::sync::atomic::Ordering::Release);
        unsafe {
            WinUsb_AbortPipe(self.winusb, self.bulk_in);
            WinUsb_AbortPipe(self.winusb, self.bulk_out);
        }
    }
}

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
pub fn enumerate_usb() -> Result<Vec<UsbDevice>> {
    Ok(enumerate_usb_sync())
}

fn enumerate_usb_sync() -> Vec<UsbDevice> {
    let mut out = Vec::new();
    for (path, devinst) in unsafe { collect_interface_paths() } {
        let (vid, pid) = parse_vid_pid(&path).unwrap_or((0, 0));
        if vid == 0 {
            continue;
        }
        let Some((bulk_in, bulk_out, mps_in, mps_out)) = (unsafe { probe_adb_interface(&path) })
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
            // Bulk OUT packetization/ZLP is defined by the OUT endpoint's own
            // wMaxPacketSize; only fall back to the IN size if firmware reports 0.
            bulk_out_mps: if mps_out == 0 { mps_in } else { mps_out },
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

mod io;
pub use io::connect_usb;
