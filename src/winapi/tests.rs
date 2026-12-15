use super::*;
use core::mem::{align_of, offset_of, size_of};

/// Pointer width decides packed(1) vs default alignment; tests branch on it.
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
    assert_eq!(size_of::<DEVPROPKEY>(), 20); // 16 + 4, no trailing padding
    assert_eq!(size_of::<USB_DEVICE_DESCRIPTOR>(), 18);
    assert_eq!(size_of::<USB_ENDPOINT_DESCRIPTOR>(), 7);
    assert_eq!(size_of::<USB_PIPE_INFO>(), 11);
    assert_eq!(size_of::<USB_STRING_DESCRIPTOR>(), 4);
    assert_eq!(size_of::<USB_DESCRIPTOR_REQUEST_0>(), 8);
    assert_eq!(size_of::<USB_DESCRIPTOR_REQUEST>(), 13);
    assert_eq!(size_of::<USB_INTERFACE_DESCRIPTOR>(), 9);
    assert_eq!(size_of::<WINUSB_PIPE_INFORMATION>(), 12);
}

/// This struct's size directly determines the `cbSize` passed to `SetupDiGetDeviceInterfaceDetailW`:
/// 6 on x86 (4-byte cbSize + 2 bytes of first char, packed) and 8 on x64 (padded to 4-byte alignment).
/// A wrong value yields `ERROR_INVALID_USER_BUFFER`, the most common SetupAPI failure.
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
        // Windows x64: Reserved(ULONG_PTR) is 8-byte aligned; struct is 32 bytes
        assert_eq!(size_of::<SP_DEVICE_INTERFACE_DATA>(), 32);
        assert_eq!(size_of::<SP_DEVINFO_DATA>(), 32);
        assert_eq!(size_of::<OVERLAPPED>(), 32);
    } else {
        // Windows x86: the SDK uses 1-byte packing; struct is 28 bytes
        assert_eq!(size_of::<SP_DEVICE_INTERFACE_DATA>(), 28);
        assert_eq!(size_of::<SP_DEVINFO_DATA>(), 28);
        assert_eq!(size_of::<OVERLAPPED>(), 20);
    }
}

/// `USB_NODE_CONNECTION_INFORMATION_EX` is packed(1) and field offsets must match byte for byte;
/// with default alignment `NumberOfOpenPipes`/`ConnectionStatus` shift and
/// hub port scanning never matches a device.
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

/// Actually call SetupAPI once: verifies linkability, ABI correctness and safe destruction.
/// With no USB devices it must return INVALID_HANDLE_VALUE or an empty set, but **must not crash**.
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
        // No such interface class (or insufficient rights): a legal return, error code should be non-zero.
        assert_ne!(unsafe { GetLastError() }, 0);
        return;
    }
    // Enumerate as many as there are; the point is no out-of-bounds access and no crash.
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
        // On x86 this struct is packed(1); copy by value before comparing to avoid unaligned field refs.
        let guid = data.InterfaceClassGuid;
        assert_eq!(guid, GUID_DEVINTERFACE_USB_DEVICE);
        index += 1;
        assert!(index < 4096, "enumeration index grew unexpectedly");
    }
    unsafe { SetupDiDestroyDeviceInfoList(dev_info) };
}
