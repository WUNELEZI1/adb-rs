//! 自写的 Win32 FFI 绑定（零第三方依赖）。
//!
//! 只声明 adb 实际调用的系统 API：SetupAPI 设备枚举、WinUSB 传输、kernel32
//! 文件/IO 原语。**不依赖任何第三方 crate**，仅由 `extern "system"`
//! 声明、常量与结构体组成——这些声明本身来自 Windows SDK 头文件，没有运行时代码。
//!
//! 布局约定（与 SDK 一致，务必保持）：
//! - `SP_DEVICE_INTERFACE_DATA` / `SP_DEVICE_INTERFACE_DETAIL_DATA_W` / `SP_DEVINFO_DATA`
//!   在 x86 上为 `packed(1)`，在 x64 上为默认对齐（这是 Windows 头文件的真实差异，
//!   `SP_DEVICE_INTERFACE_DETAIL_DATA_W` 的 `cbSize` 因此是 x86=6、x64=8）。
//! - `USB_*` 描述符结构来自 `usbioctl.h`，均为 `packed(1)`。
//! - `WINUSB_PIPE_INFORMATION`、`USB_INTERFACE_DESCRIPTOR` 为默认对齐。

#![allow(
    non_snake_case,
    non_camel_case_types,
    non_upper_case_globals,
    dead_code,
    // 保持与 Windows SDK 完全一致的命名，便于逐行对照头文件。
    clippy::upper_case_acronyms
)]

use core::ffi::c_void;

// ==================== 基础类型 ====================

/// Win32 `BOOL`（4 字节，非 Rust `bool`）。
pub type BOOL = i32;
/// 内核对象句柄（不透明指针）。
pub type HANDLE = *mut c_void;
/// SetupAPI 设备信息集句柄（x86/x64 均为指针宽度，SDK 中定义为 `HANDLE`，此处按其
/// 在 ABI 上的整型宽度声明，便于与 `-1` 比较）。
pub type HDEVINFO = isize;
/// 配置管理器返回值（`CR_SUCCESS == 0`）。
pub type CONFIGRET = u32;
/// 设备属性类型（`DEVPROP_TYPE_*`）。
pub type DEVPROPTYPE = u32;
/// WinUSB 接口句柄。
pub type WINUSB_INTERFACE_HANDLE = *mut c_void;
/// WinUSB 管道策略编号。
pub type WINUSB_PIPE_POLICY = u32;
/// USB 管道类型（`UsbdPipeTypeBulk == 2` 等）。
pub type USBD_PIPE_TYPE = i32;
/// USB 连接状态。
pub type USB_CONNECTION_STATUS = i32;

pub const TRUE: BOOL = 1;
pub const FALSE: BOOL = 0;

/// 设备访问权限。
pub const GENERIC_READ: u32 = 0x8000_0000;
pub const GENERIC_WRITE: u32 = 0x4000_0000;
/// 文件共享模式。
pub const FILE_SHARE_READ: u32 = 0x0000_0001;
pub const FILE_SHARE_WRITE: u32 = 0x0000_0002;
/// 仅打开已存在的文件/设备。
pub const OPEN_EXISTING: u32 = 3;
/// 重叠（异步）IO 标志。
pub const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;

/// 无效句柄值 `(HANDLE)-1`。
pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

// ==================== GUID / 设备属性键 ====================

/// Win32 `GUID`。
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct GUID {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

/// 设备属性键（`DEVPKEY_*`）。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct DEVPROPKEY {
    pub fmtid: GUID,
    pub pid: u32,
}

/// `GUID_DEVINTERFACE_USB_DEVICE` —— 所有 USB 设备接口（含复合设备 `MI_xx` 子接口）都注册于此。
pub const GUID_DEVINTERFACE_USB_DEVICE: GUID = GUID {
    data1: 0xA5DC_BF10,
    data2: 0x6530,
    data3: 0x11D2,
    data4: [0x90, 0x1F, 0x00, 0xC0, 0x4F, 0xB9, 0x51, 0xED],
};

/// `GUID_DEVINTERFACE_USB_HUB` —— 用于打开父 hub 查询端点与字符串描述符。
pub const GUID_DEVINTERFACE_USB_HUB: GUID = GUID {
    data1: 0xF18A_0E88,
    data2: 0xC30C,
    data3: 0x11D0,
    data4: [0x88, 0x15, 0x00, 0xA0, 0xC9, 0x06, 0xBE, 0xD8],
};

// ==================== SetupAPI ====================

/// `SetupDiGetClassDevs` 标志：仅返回当前存在的设备。
pub const DIGCF_PRESENT: u32 = 0x0000_0002;
/// `SetupDiGetClassDevs` 标志：枚举设备接口（必须与接口类 GUID 配合）。
pub const DIGCF_DEVICEINTERFACE: u32 = 0x0000_0010;

// x86 上 SetupAPI 的这几个结构是 1 字节紧凑排列；x64 上为默认对齐。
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
        // SAFETY: 全零对该 POD 结构合法。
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

/// WinUSB 管道信息。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct WINUSB_PIPE_INFORMATION {
    pub PipeType: USBD_PIPE_TYPE,
    pub PipeId: u8,
    pub MaximumPacketSize: u16,
    pub Interval: u8,
}

/// WinUSB 交替接口设置描述符。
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

// ==================== USB 描述符 / IOCTL ====================

pub const USB_DEVICE_DESCRIPTOR_TYPE: u32 = 1;
pub const USB_CONFIGURATION_DESCRIPTOR_TYPE: u32 = 2;
pub const USB_STRING_DESCRIPTOR_TYPE: u32 = 3;
pub const USB_INTERFACE_DESCRIPTOR_TYPE: u32 = 4;
pub const USB_ENDPOINT_DESCRIPTOR_TYPE: u32 = 5;

/// `USB_CONNECTION_STATUS::DeviceConnected`。
pub const USB_CONNECTION_STATUS_CONNECTED: u32 = 1;

/// `IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX`。
pub const IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX: u32 = 2_229_320;
/// `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION`。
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
        // SAFETY: 全零对该 POD 结构合法。
        unsafe { core::mem::zeroed() }
    }
}

/// 控制传输的 setup 包。
#[repr(C, packed(1))]
#[derive(Clone, Copy, Default)]
pub struct USB_DESCRIPTOR_REQUEST_0 {
    pub bmRequest: u8,
    pub bRequest: u8,
    pub wValue: u16,
    pub wIndex: u16,
    pub wLength: u16,
}

/// `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION` 的输入缓冲头。
#[repr(C, packed(1))]
#[derive(Clone, Copy)]
pub struct USB_DESCRIPTOR_REQUEST {
    pub ConnectionIndex: u32,
    pub SetupPacket: USB_DESCRIPTOR_REQUEST_0,
    pub Data: [u8; 1],
}

impl Default for USB_DESCRIPTOR_REQUEST {
    fn default() -> Self {
        // SAFETY: 全零对该 POD 结构合法。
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
        // SAFETY: 全零对该 POD 结构合法。
        unsafe { core::mem::zeroed() }
    }
}

// ==================== IO 原语结构 ====================

/// 重叠 IO 结构（本项目只传空指针，保留完整布局以便将来使用异步 IO）。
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

// ==================== 导入函数 ====================

#[link(name = "setupapi")]
unsafe extern "system" {
    /// 获取指定接口类的设备信息集。
    pub fn SetupDiGetClassDevsW(
        classguid: *const GUID,
        enumerator: *const u16,
        hwndparent: HANDLE,
        flags: u32,
    ) -> HDEVINFO;

    /// 按索引枚举接口。
    pub fn SetupDiEnumDeviceInterfaces(
        deviceinfoset: HDEVINFO,
        deviceinfodata: *const SP_DEVINFO_DATA,
        interfaceclassguid: *const GUID,
        memberindex: u32,
        deviceinterfacedata: *mut SP_DEVICE_INTERFACE_DATA,
    ) -> BOOL;

    /// 取接口详情（设备路径），可同时回填 `SP_DEVINFO_DATA`。
    pub fn SetupDiGetDeviceInterfaceDetailW(
        deviceinfoset: HDEVINFO,
        deviceinterfacedata: *const SP_DEVICE_INTERFACE_DATA,
        deviceinterfacedetaildata: *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W,
        deviceinterfacedetaildatasize: u32,
        requiredsize: *mut u32,
        deviceinfodata: *mut SP_DEVINFO_DATA,
    ) -> BOOL;

    /// 销毁设备信息集。
    pub fn SetupDiDestroyDeviceInfoList(deviceinfoset: HDEVINFO) -> BOOL;
}

#[link(name = "cfgmgr32")]
unsafe extern "system" {
    /// 取父设备节点。
    pub fn CM_Get_Parent(pdndevinst: *mut u32, dndevinst: u32, ulflags: u32) -> CONFIGRET;

    /// 读设备节点属性（用于 `DEVPKEY_Device_SerialNumber`）。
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
    /// 由设备句柄创建 WinUSB 接口句柄。
    pub fn WinUsb_Initialize(
        devicehandle: HANDLE,
        interfacehandle: *mut WINUSB_INTERFACE_HANDLE,
    ) -> BOOL;

    /// 释放 WinUSB 接口句柄。
    pub fn WinUsb_Free(interfacehandle: WINUSB_INTERFACE_HANDLE) -> BOOL;

    /// 查询（交替）接口设置。
    pub fn WinUsb_QueryInterfaceSettings(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        alternateinterfacenumber: u8,
        usbaltinterfacedescriptor: *mut USB_INTERFACE_DESCRIPTOR,
    ) -> BOOL;

    /// 按索引查询管道。
    pub fn WinUsb_QueryPipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        alternateinterfacenumber: u8,
        pipeindex: u8,
        pipeinformation: *mut WINUSB_PIPE_INFORMATION,
    ) -> BOOL;

    /// 写批量管道。
    pub fn WinUsb_WritePipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        buffer: *const u8,
        bufferlength: u32,
        lengthtransferred: *mut u32,
        overlapped: *const OVERLAPPED,
    ) -> BOOL;

    /// 读批量管道。
    pub fn WinUsb_ReadPipe(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        buffer: *mut u8,
        bufferlength: u32,
        lengthtransferred: *mut u32,
        overlapped: *const OVERLAPPED,
    ) -> BOOL;

    /// 设置管道策略（如 `PIPE_TRANSFER_TIMEOUT`）。
    pub fn WinUsb_SetPipePolicy(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        pipeid: u8,
        policytype: WINUSB_PIPE_POLICY,
        valuelength: u32,
        value: *const c_void,
    ) -> BOOL;

    /// 中止指定管道上的未完成传输（断开连接时调用，避免驱动挂住）。
    pub fn WinUsb_AbortPipe(interfacehandle: WINUSB_INTERFACE_HANDLE, pipeid: u8) -> BOOL;

    /// 复位管道（清除 STALL / halt 状态）。
    pub fn WinUsb_ResetPipe(interfacehandle: WINUSB_INTERFACE_HANDLE, pipeid: u8) -> BOOL;

    /// 打开复合设备的关联接口（`MI_xx`）。
    pub fn WinUsb_GetAssociatedInterface(
        interfacehandle: WINUSB_INTERFACE_HANDLE,
        associatedinterfaceindex: u8,
        associatedinterfacehandle: *mut WINUSB_INTERFACE_HANDLE,
    ) -> BOOL;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    /// 打开文件/设备。
    pub fn CreateFileW(
        lpfilename: *const u16,
        dwdesiredaccess: u32,
        dwsharemode: u32,
        lpsecurityattributes: *const c_void,
        dwcreationdisposition: u32,
        dwflagsandattributes: u32,
        htemplatefile: HANDLE,
    ) -> HANDLE;

    /// 同步读。
    pub fn ReadFile(
        hfile: HANDLE,
        lpbuffer: *mut u8,
        nnumberofbytestoread: u32,
        lpnumberofbytesread: *mut u32,
        lpoverlapped: *mut OVERLAPPED,
    ) -> BOOL;

    /// 同步写。
    pub fn WriteFile(
        hfile: HANDLE,
        lpbuffer: *const u8,
        nnumberofbytestowrite: u32,
        lpnumberofbyteswritten: *mut u32,
        lpoverlapped: *mut OVERLAPPED,
    ) -> BOOL;

    /// 设备 IO 控制。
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

    /// 关闭句柄。
    pub fn CloseHandle(hobject: HANDLE) -> BOOL;

    /// 取当前线程最近一次错误码。
    pub fn GetLastError() -> u32;
}

// ==================== 布局断言 ====================
//
// FFI 结构体的字段顺序/对齐一旦与 SDK 不符，会出现「参数被截断、返回值错位」这类
// 难以定位的运行期故障。这里在编译期把关键尺寸钉死：任何平台/改动导致的布局漂移
// 都会直接变成编译错误。
const _: () = {
    use core::mem::size_of;

    // 通用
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

    // SetupAPI：x86 为 packed(1)，x64 为默认对齐（这也是 cbSize 的取值来源）
    #[cfg(target_arch = "x86")]
    {
        assert!(size_of::<SP_DEVICE_INTERFACE_DATA>() == 28);
        assert!(size_of::<SP_DEVINFO_DATA>() == 28);
        // SDK 在 x86 上正是 6（4 字节 cbSize + 2 字节首字符，packed）
        assert!(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() == 6);
        assert!(size_of::<OVERLAPPED>() == 20);
    }
    #[cfg(target_arch = "x86_64")]
    {
        assert!(size_of::<SP_DEVICE_INTERFACE_DATA>() == 32);
        assert!(size_of::<SP_DEVINFO_DATA>() == 32);
        // x64 上因 4 字节对齐补齐为 8，官方实现也以 8 作为 cbSize
        assert!(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() == 8);
        assert!(size_of::<OVERLAPPED>() == 32);
    }
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    /// 指针宽度决定 SDK 结构是 packed(1) 还是默认对齐，测试按位宽分支。
    const X64: bool = cfg!(target_pointer_width = "64");

    #[test]
    fn guid_constants_match_sdk_definition() {
        // {A5DCBF10-6530-11D2-901F-00C04FB951ED}
        let g = GUID_DEVINTERFACE_USB_DEVICE;
        assert_eq!(g.data1, 0xA5DC_BF10);
        assert_eq!(g.data2, 0x6530);
        assert_eq!(g.data3, 0x11D2);
        assert_eq!(g.data4, [0x90, 0x1F, 0x00, 0xC0, 0x4F, 0xB9, 0x51, 0xED]);

        // {F18A0E88-C30C-11D0-8815-00A0C906BED8}
        let h = GUID_DEVINTERFACE_USB_HUB;
        assert_eq!(h.data1, 0xF18A_0E88);
        assert_eq!(h.data2, 0xC30C);
        assert_eq!(h.data3, 0x11D0);
        assert_eq!(h.data4, [0x88, 0x15, 0x00, 0xA0, 0xC9, 0x06, 0xBE, 0xD8]);
    }

    #[test]
    fn win32_constants_match_sdk() {
        // setupapi.h
        assert_eq!(DIGCF_PRESENT, 0x0000_0002);
        assert_eq!(DIGCF_DEVICEINTERFACE, 0x0000_0010);
        // usbioctl.h / usb.h
        assert_eq!(USB_DEVICE_DESCRIPTOR_TYPE, 1);
        assert_eq!(USB_CONFIGURATION_DESCRIPTOR_TYPE, 2);
        assert_eq!(USB_STRING_DESCRIPTOR_TYPE, 3);
        assert_eq!(USB_INTERFACE_DESCRIPTOR_TYPE, 4);
        assert_eq!(USB_ENDPOINT_DESCRIPTOR_TYPE, 5);
        // CTL_CODE(USB_DEVICE_TYPE(0x22), 0x04/0x02, METHOD_BUFFERED, FILE_ANY_ACCESS)
        assert_eq!(IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, 0x0022_0410);
        assert_eq!(IOCTL_USB_GET_NODE_CONNECTION_INFORMATION_EX, 0x0022_0448);
        // winnt.h / winbase.h
        assert_eq!(INVALID_HANDLE_VALUE, -1isize as HANDLE);
        assert_eq!(GENERIC_READ, 0x8000_0000);
        assert_eq!(GENERIC_WRITE, 0x4000_0000);
        assert_eq!(OPEN_EXISTING, 3);
        assert_eq!(FILE_FLAG_OVERLAPPED, 0x4000_0000);
    }

    #[test]
    fn fixed_layout_unaffected_by_pointer_width() {
        assert_eq!(size_of::<GUID>(), 16);
        assert_eq!(align_of::<GUID>(), 4);
        assert_eq!(size_of::<DEVPROPKEY>(), 20); // 16 + 4，无尾部填充
        assert_eq!(size_of::<USB_DEVICE_DESCRIPTOR>(), 18);
        assert_eq!(size_of::<USB_ENDPOINT_DESCRIPTOR>(), 7);
        assert_eq!(size_of::<USB_PIPE_INFO>(), 11);
        assert_eq!(size_of::<USB_STRING_DESCRIPTOR>(), 4);
        assert_eq!(size_of::<USB_DESCRIPTOR_REQUEST_0>(), 8);
        assert_eq!(size_of::<USB_DESCRIPTOR_REQUEST>(), 13);
        assert_eq!(size_of::<USB_INTERFACE_DESCRIPTOR>(), 9);
        assert_eq!(size_of::<WINUSB_PIPE_INFORMATION>(), 12);
    }

    /// 这个结构的尺寸直接决定传给 `SetupDiGetDeviceInterfaceDetailW` 的 `cbSize`：
    /// x86 = 6（4 字节 cbSize + 2 字节首字符，packed），x64 = 8（补齐到 4 字节对齐）。
    /// 传错会得到 `ERROR_INVALID_USER_BUFFER`，是 SetupAPI 最常见的失败原因。
    #[test]
    fn detail_data_cbsize_is_6_on_x86_and_8_on_x64() {
        let expect = if X64 { 8 } else { 6 };
        assert_eq!(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>(), expect);
        assert_eq!(offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath), 4);
    }

    #[test]
    fn setupapi_struct_layouts_match_sdk() {
        assert_eq!(offset_of!(SP_DEVICE_INTERFACE_DATA, InterfaceClassGuid), 4);
        assert_eq!(offset_of!(SP_DEVICE_INTERFACE_DATA, Flags), 20);
        assert_eq!(offset_of!(SP_DEVINFO_DATA, ClassGuid), 4);
        assert_eq!(offset_of!(SP_DEVINFO_DATA, DevInst), 20);
        assert_eq!(offset_of!(SP_DEVINFO_DATA, Reserved), 24);

        if X64 {
            // Windows x64：Reserved(ULONG_PTR) 8 字节对齐，结构 32 字节
            assert_eq!(size_of::<SP_DEVICE_INTERFACE_DATA>(), 32);
            assert_eq!(size_of::<SP_DEVINFO_DATA>(), 32);
            assert_eq!(size_of::<OVERLAPPED>(), 32);
        } else {
            // Windows x86：SDK 用 1 字节紧凑排列，结构 28 字节
            assert_eq!(size_of::<SP_DEVICE_INTERFACE_DATA>(), 28);
            assert_eq!(size_of::<SP_DEVINFO_DATA>(), 28);
            assert_eq!(size_of::<OVERLAPPED>(), 20);
        }
    }

    /// `USB_NODE_CONNECTION_INFORMATION_EX` 是 packed(1)，字段偏移必须逐字节吻合；
    /// 若退化为默认对齐，`NumberOfOpenPipes`/`ConnectionStatus` 会整体错位，
    /// 导致 hub 端口扫描永远匹配不到设备。
    #[test]
    fn usb_node_connection_info_ex_field_offsets() {
        use USB_NODE_CONNECTION_INFORMATION_EX as T;
        assert_eq!(offset_of!(T, DeviceDescriptor), 4);
        assert_eq!(offset_of!(T, CurrentConfigurationValue), 22);
        assert_eq!(offset_of!(T, Speed), 23);
        assert_eq!(offset_of!(T, DeviceIsHub), 24);
        assert_eq!(offset_of!(T, DeviceAddress), 25);
        assert_eq!(offset_of!(T, NumberOfOpenPipes), 27);
        assert_eq!(offset_of!(T, ConnectionStatus), 31);
        assert_eq!(offset_of!(T, PipeList), 35);
        assert_eq!(size_of::<T>(), 46);
    }

    /// 真正调用一次 SetupAPI：验证声明可链接、参数 ABI 正确、返回后可安全销毁。
    /// 无 USB 设备时应返回 INVALID_HANDLE_VALUE 或空设备集，但**不能崩溃**。
    #[test]
    fn setupapi_enumeration_smoke() {
        let dev_info = unsafe {
            SetupDiGetClassDevsW(
                &GUID_DEVINTERFACE_USB_DEVICE,
                core::ptr::null(),
                core::ptr::null_mut(),
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            )
        };
        assert_eq!(size_of::<HDEVINFO>(), size_of::<usize>());

        if dev_info == -1 {
            // 无该接口类（或权限不足）：合法返回，错误码应非 0。
            assert_ne!(unsafe { GetLastError() }, 0);
            return;
        }
        // 枚举到多少算多少，关键是不越界、不崩。
        let mut index = 0u32;
        loop {
            let mut data: SP_DEVICE_INTERFACE_DATA = unsafe { core::mem::zeroed() };
            data.cbSize = size_of::<SP_DEVICE_INTERFACE_DATA>() as u32;
            let ok = unsafe {
                SetupDiEnumDeviceInterfaces(
                    dev_info,
                    core::ptr::null(),
                    &GUID_DEVINTERFACE_USB_DEVICE,
                    index,
                    &mut data,
                )
            };
            if ok == 0 {
                break;
            }
            // x86 下该结构是 packed(1)，先按值复制再比较，避免对字段取未对齐引用。
            let guid = data.InterfaceClassGuid;
            assert_eq!(guid, GUID_DEVINTERFACE_USB_DEVICE);
            index += 1;
            assert!(index < 4096, "枚举索引异常增长");
        }
        unsafe { SetupDiDestroyDeviceInfoList(dev_info) };
    }
}
