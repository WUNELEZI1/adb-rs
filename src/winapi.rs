//! Hand-written Win32 FFI bindings (zero third-party dependencies).
//!
//! Declares only the system APIs adb actually calls: SetupAPI enumeration, WinUSB transfers and
//! kernel32 file/IO primitives. **No third-party crate** is used; everything is `extern "system"`
//! declarations, constants and structs derived from the Windows SDK headers, with no runtime code.
//!
//! Layout rules (must match the SDK):
//! - `SP_DEVICE_INTERFACE_DATA` / `SP_DEVICE_INTERFACE_DETAIL_DATA_W` / `SP_DEVINFO_DATA`
//!   is `packed(1)` on x86 and default-aligned on x64 (a real difference in the Windows headers;
//!   hence `SP_DEVICE_INTERFACE_DETAIL_DATA_W` has `cbSize` 6 on x86 and 8 on x64).
//! - `USB_*` descriptor structs come from `usbioctl.h` and are all `packed(1)`.
//! - `WINUSB_PIPE_INFORMATION` and `USB_INTERFACE_DESCRIPTOR` use default alignment.

#![allow(
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    dead_code,
    // Names match the Windows SDK exactly for line-by-line comparison with the headers.
    clippy::upper_case_acronyms
)]

use core::ffi::c_void;

// ==================== basic types ====================

/// Win32 `BOOL` (4 bytes, not Rust `bool`).
pub type BOOL = i32;
/// Kernel object handle (opaque pointer).
pub type HANDLE = *mut c_void;
/// SetupAPI device information set handle (pointer-sized on x86/x64; the SDK defines it as `HANDLE`,
/// declared here at its ABI integer width for comparison with `-1`).
pub type HDEVINFO = isize;
/// Configuration Manager return value (`CR_SUCCESS == 0`).
pub type CONFIGRET = u32;
/// Device property type (`DEVPROP_TYPE_*`).
pub type DEVPROPTYPE = u32;
/// WinUSB interface handle.
pub type WINUSB_INTERFACE_HANDLE = *mut c_void;
/// WinUSB pipe policy id.
pub type WINUSB_PIPE_POLICY = u32;
/// USB pipe type (`UsbdPipeTypeBulk == 2`, etc.).
pub type USBD_PIPE_TYPE = i32;
/// USB connection status.
pub type USB_CONNECTION_STATUS = i32;

pub const TRUE: BOOL = 1;
pub const FALSE: BOOL = 0;

// ===== console mode (for `adb shell` interactive sessions) =====

/// Standard input handle index for `GetStdHandle`.
pub const STD_INPUT_HANDLE: u32 = -10isize as u32;
/// Standard output handle index for `GetStdHandle`.
pub const STD_OUTPUT_HANDLE: u32 = -11isize as u32;

/// Console mode: characters are echoed as they are typed.
pub const ENABLE_ECHO_INPUT: u32 = 0x0004;
/// Console mode: input is processed line by line (Enter submits the line).
pub const ENABLE_LINE_INPUT: u32 = 0x0002;
/// Console mode: control characters are processed (Ctrl-C etc.).
pub const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
/// Console mode: Ctrl-C is not reported but handled by the console itself.
pub const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

/// Device access rights.
pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
/// File sharing mode.
pub const FILE_SHARE_READ: u32 = 0x0000_0001;
pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
/// Open only an existing file/device.
pub const OPEN_EXISTING: u32 = 3;
/// Overlapped (asynchronous) IO flag.
pub const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

/// Invalid handle value `(HANDLE)-1`.
pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

// ==================== GUIDs / device property keys ====================

/// Win32 `GUID`.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// Device property key (`DEVPKEY_*`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DEVPROPKEY {
    pub fmtid: GUID,
    pub pid: u32,
}

/// `GUID_DEVINTERFACE_USB_DEVICE` -- every USB device interface (including `MI_xx` children) registers here.
pub const GUID_DEVINTERFACE_USB_DEVICE: GUID = GUID {
    data1: 0xA5DC_BF10,
    data2: 0x6530,
    data3: 0x11D2,
    data4: [0x90, 0x1F, 0x00, 0xC0, 0x4F, 0xB9, 0x51, 0xED],
};

/// `GUID_DEVINTERFACE_USB_HUB` -- used to open the parent hub for endpoint and string descriptors.
pub const GUID_DEVINTERFACE_USB_HUB: GUID = GUID {
    data1: 0xF18A_0E88,
    data2: 0xC30C,
    data3: 0x11D0,
    data4: [0x88, 0x15, 0x00, 0xA0, 0xC9, 0x06, 0xBE, 0xD8],
};

// ==================== SetupAPI ====================

/// `SetupDiGetClassDevs` flag: return only devices currently present.
pub const DIGCF_PRESENT: u32 = 0x0000_0002;
/// `SetupDiGetClassDevs` flag: enumerate device interfaces (requires an interface class GUID).
pub const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;

// These SetupAPI structs are 1-byte packed on x86 and default-aligned on x64.
#[cfg_attr(target_arch = "x86", repr(C, packed(1)))]
#[cfg_attr(not(target_arch = "x86"), repr(C))]
#[derive(Clone, Copy, Default)]
pub struct SP_DEVICE_INTERFACE_DATA {
    pub cbSize: u32,
    pub InterfaceClassGuid: GUID,
    pub Flags: u32,
    pub Reserved: usize,
}

#[cfg_attr(target_arch = "x86", repr(C, packed(1)))]
#[cfg_attr(not(target_arch = "x86"), repr(C))]
#[derive(Clone, Copy)]
pub struct SP_DEVICE_INTERFACE_DETAIL_DATA_W {
    pub cbSize: u32,
    pub DevicePath: [u16; 1],
}

impl Default for SP_DEVICE_INTERFACE_DETAIL_DATA_W {
    fn default() -> Self {
        // SAFETY: all-zero is valid for this POD struct.
        unsafe { core::mem::zeroed() }
    }
}

#[cfg_attr(target_arch = "x86", repr(C, packed(1)))]
#[cfg_attr(not(target_arch = "x86"), repr(C))]
#[derive(Clone, Copy, Default)]
pub struct SP_DEVINFO_DATA {
    pub cbSize: u32,
    pub ClassGuid: GUID,
    pub DevInst: u32,
    pub Reserved: usize,
}

// ==================== WinUSB ====================

/// WinUSB pipe information.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct WINUSB_PIPE_INFORMATION {
    pub PipeType: USBD_PIPE_TYPE,
    pub PipeId: u8,
    pub MaximumPacketSize: u16,
    pub Interval: u8,
}

/// WinUSB alternate interface setting descriptor.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct USB_INTERFACE_DESCRIPTOR {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bInterfaceNumber: u8,
    pub bAlternateSetting: u8,
    pub bNumEndpoints: u8,
    pub bInterfaceClass: u8,
    pub bInterfaceSubClass: u8,
    pub bInterfaceProtocol: u8,
    pub iInterface: u8,
}

// ==================== USB descriptors / IOCTL ====================

pub const USB_DEVICE_DESCRIPTOR_TYPE: u32 = 1;
pub const USB_CONFIGURATION_DESCRIPTOR_TYPE: u32 = 2;
pub const USB_STRING_DESCRIPTOR_TYPE: u32 = 3;
pub const USB_INTERFACE_DESCRIPTOR_TYPE: u32 = 4;
pub const USB_ENDPOINT_DESCRIPTOR_TYPE: u32 = 5;

/// `USB_CONNECTION_STATUS::DeviceConnected`.
pub const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// `IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX`.
pub const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX: u32 = 2_229_320;
/// `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION`.
pub const IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION: u32 = 2_229_264;

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct USB_DEVICE_DESCRIPTOR {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bcdUSB: u16,
    pub bDeviceClass: u8,
    pub bDeviceSubClass: u8,
    pub bDeviceProtocol: u8,
    pub bMaxPacketSize0: u8,
    pub idVendor: u16,
    pub idProduct: u16,
    pub bcdDevice: u16,
    pub iManufacturer: u8,
    pub iProduct: u8,
    pub iSerialNumber: u8,
    pub bNumConfigurations: u8,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct USB_ENDPOINT_DESCRIPTOR {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bEndpointAddress: u8,
    pub bmAttributes: u8,
    pub wMaxPacketSize: u16,
    pub bInterval: u8,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct USB_PIPE_INFO {
    pub EndpointDescriptor: USB_ENDPOINT_DESCRIPTOR,
    pub ScheduleOffset: u32,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct USB_NODE_CONNECTION_INFORMATION_EX {
    pub ConnectionIndex: u32,
    pub DeviceDescriptor: USB_DEVICE_DESCRIPTOR,
    pub CurrentConfigurationValue: u8,
    pub Speed: u8,
    pub DeviceIsHub: bool,
    pub DeviceAddress: u16,
    pub NumberOfOpenPipes: u32,
    pub ConnectionStatus: USB_CONNECTION_STATUS,
    pub PipeList: [USB_PIPE_INFO; 1],
}

impl Default for USB_NODE_CONNECTION_INFORMATION_EX {
    fn default() -> Self {
        // SAFETY: all-zero is valid for this POD struct.
        unsafe { core::mem::zeroed() }
    }
}

/// Setup packet for control transfers.
#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct USB_DESCRIPTOR_REQUEST_0 {
    pub bmRequest: u8,
    pub bRequest: u8,
    pub wValue: u16,
    pub wIndex: u16,
    pub wLength: u16,
}

/// Input buffer header for `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION`.
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct USB_DESCRIPTOR_REQUEST {
    pub ConnectionIndex: u32,
    pub SetupPacket: USB_DESCRIPTOR_REQUEST_0,
    pub Data: [u8; 1],
}

impl Default for USB_DESCRIPTOR_REQUEST {
    fn default() -> Self {
        // SAFETY: all-zero is valid for this POD struct.
        unsafe { core::mem::zeroed() }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct USB_STRING_DESCRIPTOR {
    pub bLength: u8,
    pub bDescriptorType: u8,
    pub bString: [u16; 1],
}

impl Default for USB_STRING_DESCRIPTOR {
    fn default() -> Self {
        // SAFETY: all-zero is valid for this POD struct.
        unsafe { core::mem::zeroed() }
    }
}

// ==================== IO primitive structs ====================

/// Overlapped IO struct (only null pointers are passed today; the layout is kept for future async IO).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct OVERLAPPED {
    pub Internal: usize,
    pub InternalHigh: usize,
    pub Anonymous: OVERLAPPED_0,
    pub hEvent: HANDLE,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union OVERLAPPED_0 {
    pub Anonymous: OVERLAPPED_0_0,
    pub Pointer: *mut c_void,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct OVERLAPPED_0_0 {
    pub Offset: u32,
    pub OffsetHigh: u32,
}

// ==================== imported functions ====================

#[link(name = "setupapi")]
unsafe extern "system" {
    /// Get a device information set for an interface class.
    pub fn SetupDiGetClassDevsW(
        classguid: *const GUID,
        enumerator: *const u16,
        hwndparent: HANDLE,
        flags: u32,
    ) -> HDEVINFO;

    /// Enumerate interfaces by index.
    pub fn SetupDiEnumDeviceInterfaces(
        deviceinfoset: HDEVINFO,
        deviceinfodata: *const SP_DEVINFO_DATA,
        interfaceclassguid: *const GUID,
        memberindex: u32,
        deviceinterfacedata: *mut SP_DEVICE_INTERFACE_DATA,
    ) -> BOOL;

    /// Get interface details (device path) and optionally fill `SP_DEVINFO_DATA`.
    pub fn SetupDiGetDeviceInterfaceDetailW(
        deviceinfoset: HDEVINFO,
        deviceinterfacedata: *const SP_DEVICE_INTERFACE_DATA,
        deviceinterfacedetaildata: *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        deviceinterfacedetaildatasize: u32,
        requiredsize: *mut u32,
        deviceinfodata: *mut SP_DEVINFO_DATA,
    ) -> BOOL;

    /// Destroy a device information set.
    pub fn SetupDiDestroyDeviceInfoList(deviceinfoset: HDEVINFO) -> BOOL;
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    /// Get the parent device node.
    pub fn CM_Get_Parent(pdndevinst: *mut u32, dndevinst: u32, ulflags: u32) -> CONFIGRET;

    /// Read a device node property (used for `DEVPKEY_Device_SerialNumber`).
    pub fn CM_Get_DevNode_PropertyW(
        dndevinst: u32,
        propertykey: *const DEVPROPKEY,
        propertytype: *mut DEVPROPTYPE,
        propertybuffer: *mut u8,
        propertybuffersize: *mut u32,
        ulflags: u32,
    ) -> CONFIGRET;
}

#[link(name = "winusb")]
unsafe extern "system" {
    /// Create a WinUSB interface handle from a device handle.
    pub fn WinUsb_Initialize(
        devicehandle: HANDLE,
        interfacehandle: *mut WINUSB_INTERFACE_HANDLE,
    ) -> BOOL;

    /// Release a WinUSB interface handle.
    pub fn WinUsb_Free(interfacehandle: WINUSB_INTERFACE_HANDLE) -> BOOL;

    /// Query (alternate) interface settings.
    pub fn WinUsb_QueryInterfaceSettings(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        alternateinterfacenumber: u8,
        usbaltinterfacedescriptor: *mut USB_INTERFACE_DESCRIPTOR,
    ) -> BOOL;

    /// Query a pipe by index.
    pub fn WinUsb_QueryPipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        alternateinterfacenumber: u8,
        pipeindex: u8,
        pipeinformation: *mut WINUSB_PIPE_INFORMATION,
    ) -> BOOL;

    /// Write to a bulk pipe.
    pub fn WinUsb_WritePipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        buffer: *const u8,
        bufferlength: u32,
        lengthtransferred: *mut u32,
        overlapped: *const OVERLAPPED,
    ) -> BOOL;

    /// Read from a bulk pipe.
    pub fn WinUsb_ReadPipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        buffer: *mut u8,
        bufferlength: u32,
        lengthtransferred: *mut u32,
        overlapped: *const OVERLAPPED,
    ) -> BOOL;

    /// Set a pipe policy (e.g. `PIPE_TRANSFER_TIMEOUT`).
    pub fn WinUsb_SetPipePolicy(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        policytype: WINUSB_PIPE_POLICY,
        valuelength: u32,
        value: *const c_void,
    ) -> BOOL;

    /// Abort pending transfers on a pipe (called on disconnect to avoid a stuck driver).
    pub fn WinUsb_AbortPipe(interfacehandle: WINUSB_INTERFACE_HANDLE, pipeid: u8) -> BOOL;

    /// Reset a pipe (clear STALL/halt state).
    pub fn WinUsb_ResetPipe(interfacehandle: WINUSB_INTERFACE_HANDLE, pipeid: u8) -> BOOL;

    /// Open an associated interface of a composite device (`MI_xx`).
    pub fn WinUsb_GetAssociatedInterface(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        associatedinterfaceindex: u8,
        associatedinterfacehandle: *mut WINUSB_INTERFACE_HANDLE,
    ) -> BOOL;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    /// Open a file/device.
    pub fn CreateFileW(
        lpfilename: *const u16,
        dwdesiredaccess: u32,
        dwsharemode: u32,
        lpsecurityattributes: *const c_void,
        dwcreationdisposition: u32,
        dwflagsandattributes: u32,
        htemplatefile: HANDLE,
    ) -> HANDLE;

    /// Synchronous read.
    pub fn ReadFile(
        hfile: HANDLE,
        lpbuffer: *mut u8,
        nnumberofbytestoread: u32,
        lpnumberofbytesread: *mut u32,
        lpoverlapped: *mut OVERLAPPED,
    ) -> BOOL;

    /// Synchronous write.
    pub fn WriteFile(
        hfile: HANDLE,
        lpbuffer: *const u8,
        nnumberofbytestowrite: u32,
        lpnumberofbyteswritten: *mut u32,
        lpoverlapped: *mut OVERLAPPED,
    ) -> BOOL;

    /// Device IO control.
    pub fn DeviceIoControl(
        hdevice: HANDLE,
        dwiocontrolcode: u32,
        lpinbuffer: *const c_void,
        ninbuffersize: u32,
        lpoutbuffer: *mut c_void,
        noutbuffersize: u32,
        lpbytesreturned: *mut u32,
        lpoverlapped: *mut OVERLAPPED,
    ) -> BOOL;

    /// Close a handle.
    pub fn CloseHandle(hobject: HANDLE) -> BOOL;

    /// Get the calling thread's last error code.
    pub fn GetLastError() -> u32;

    /// Get the standard input handle (console mode control).
    pub fn GetStdHandle(nstdhandle: u32) -> HANDLE;

    /// Query the console mode flags of a handle.
    pub fn GetConsoleMode(hconsolehandle: HANDLE, lpmode: *mut u32) -> BOOL;

    /// Set the console mode flags of a handle.
    pub fn SetConsoleMode(hconsolehandle: HANDLE, dwmode: u32) -> BOOL;
}

// ==================== layout assertions ====================
//
// If an FFI struct's field order/alignment diverges from the SDK, failures such as truncated
// arguments or misplaced return values are hard to diagnose. Key sizes are pinned at compile
// time here, so any layout drift becomes a compile error.
const _: () = {
    use core::mem::size_of;

    // common
    assert!(size_of::<GUID>() == 16);
    assert!(size_of::<DEVPROPKEY>() == 20);
    assert!(size_of::<USB_DEVICE_DESCRIPTOR>() == 18);
    assert!(size_of::<USB_ENDPOINT_DESCRIPTOR>() == 7);
    assert!(size_of::<USB_PIPE_INFO>() == 11);
    assert!(size_of::<USB_NODE_CONNECTION_INFORMATION_EX>() == 46);
    assert!(size_of::<USB_DESCRIPTOR_REQUEST_0>() == 8);
    assert!(size_of::<USB_DESCRIPTOR_REQUEST>() == 13);
    assert!(size_of::<USB_STRING_DESCRIPTOR>() == 4);
    assert!(size_of::<WINUSB_PIPE_INFORMATION>() == 12);
    assert!(size_of::<USB_INTERFACE_DESCRIPTOR>() == 9);

    // SetupAPI: packed(1) on x86, default alignment on x64 (which also determines cbSize)
    #[cfg(target_arch = "x86")]
    {
        assert!(size_of::<SP_DEVICE_INTERFACE_DATA>() == 28);
        assert!(size_of::<SP_DEVINFO_DATA>() == 28);
        // The SDK gives 6 on x86 (4-byte cbSize + 2 bytes of first char, packed)
        assert!(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() == 6);
        assert!(size_of::<OVERLAPPED>() == 20);
    }
    #[cfg(target_arch = "x86_64")]
    {
        assert!(size_of::<SP_DEVICE_INTERFACE_DATA>() == 32);
        assert!(size_of::<SP_DEVINFO_DATA>() == 32);
        // on x64 it pads to 8 with 4-byte alignment, and official code passes 8 as cbSize
        assert!(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() == 8);
        assert!(size_of::<OVERLAPPED>() == 32);
    }
};

#[cfg(test)]
mod tests;
