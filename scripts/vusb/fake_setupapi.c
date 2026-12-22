/*
 * Minimal SetupAPI replacement used only by the virtual-USB test harness.
 * It exposes exactly one USB device interface path (from ADB_FAKE_USB_PATH)
 * so a real Windows adb-rs.exe binary can enumerate a device under Wine.
 */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>

typedef struct {
    uint32_t Data1;
    uint16_t Data2;
    uint16_t Data3;
    uint8_t Data4[8];
} GUID_T;

typedef struct {
    uint32_t cbSize;
    GUID_T InterfaceClassGuid;
    uint32_t Flags;
    uintptr_t Reserved;
} SP_DEVICE_INTERFACE_DATA_T;

typedef struct {
    uint32_t cbSize;
    GUID_T ClassGuid;
    uint32_t DevInst;
    uintptr_t Reserved;
} SP_DEVINFO_DATA_T;

typedef struct {
    uint32_t cbSize;
    uint16_t DevicePath[1];
} SP_DEVICE_INTERFACE_DETAIL_DATA_W_T;

static void fake_path(wchar_t *out, DWORD cap) {
    DWORD n = GetEnvironmentVariableW(L"ADB_FAKE_USB_PATH", out, cap);
    if (n == 0 || n >= cap) {
        wcscpy(out, L"C:\\fakeusb\\usb#vid_2e17&pid_a001#FakeADB001");
    }
}

__declspec(dllexport) void *WINAPI SetupDiGetClassDevsW(
    const GUID_T *classguid, const wchar_t *enumerator, HWND hwnd, DWORD flags) {
    (void)enumerator; (void)hwnd; (void)flags;
    /* AOSP opens the hub class with a GUID; other callers may pass NULL. */
    (void)classguid;
    SetLastError(0);
    return (void *)(intptr_t)0x1000;
}

__declspec(dllexport) BOOL WINAPI SetupDiEnumDeviceInterfaces(
    void *devset, const SP_DEVINFO_DATA_T *devinfo, const GUID_T *classguid,
    DWORD index, SP_DEVICE_INTERFACE_DATA_T *iface) {
    (void)devset; (void)devinfo;
    if (index != 0) {
        SetLastError(259); /* ERROR_NO_MORE_ITEMS */
        return FALSE;
    }
    if (iface == NULL) {
        SetLastError(87);
        return FALSE;
    }
    if (classguid != NULL) iface->InterfaceClassGuid = *classguid;
    iface->Flags = 1;
    iface->Reserved = 0;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiGetDeviceInterfaceDetailW(
    void *devset, const SP_DEVICE_INTERFACE_DATA_T *iface,
    SP_DEVICE_INTERFACE_DETAIL_DATA_W_T *detail, DWORD detail_size,
    DWORD *required, SP_DEVINFO_DATA_T *devinfo) {
    (void)devset; (void)iface;
    wchar_t path[512];
    fake_path(path, 512);
    DWORD need = 8 + (DWORD)((wcslen(path) + 1) * sizeof(wchar_t));
    if (required != NULL) *required = need;
    if (detail == NULL || detail_size < need) {
        SetLastError(122); /* ERROR_INSUFFICIENT_BUFFER */
        return FALSE;
    }
    /* Match the ABI the client expects: cbSize is 8 on x64 (6 on x86) and
     * the NUL-terminated UTF-16 path starts right after the 4-byte cbSize. */
    detail->cbSize = sizeof(void *) == 4 ? 6 : 8;
    memcpy((uint8_t *)detail + 4, path, (wcslen(path) + 1) * sizeof(wchar_t));
    if (devinfo != NULL) {
        devinfo->DevInst = 1;
        devinfo->Reserved = 0;
        memset(&devinfo->ClassGuid, 0, sizeof(devinfo->ClassGuid));
    }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiDestroyDeviceInfoList(void *devset) {
    (void)devset;
    return TRUE;
}

/* ---- ANSI variants and helpers imported by the official adb.exe ---- */

static void fake_path_a(char *out, DWORD cap) {
    wchar_t w[512];
    fake_path(w, 512);
    WideCharToMultiByte(CP_ACP, 0, w, -1, out, (int)cap, NULL, NULL);
}

__declspec(dllexport) void *WINAPI SetupDiGetClassDevsA(
    const GUID_T *classguid, const char *enumerator, HWND hwnd, DWORD flags) {
    (void)enumerator; (void)hwnd; (void)flags;
    (void)classguid;
    SetLastError(0);
    return (void *)(intptr_t)0x1000;
}

__declspec(dllexport) BOOL WINAPI SetupDiGetDeviceInterfaceDetailA(
    void *devset, const SP_DEVICE_INTERFACE_DATA_T *iface,
    void *detail, DWORD detail_size, DWORD *required, SP_DEVINFO_DATA_T *devinfo) {
    (void)devset; (void)iface;
    char path[512];
    fake_path_a(path, sizeof(path));
    DWORD need = 8 + (DWORD)strlen(path) + 1;
    if (required != NULL) *required = need;
    if (detail == NULL || detail_size < need) {
        SetLastError(122);
        return FALSE;
    }
    uint32_t cb = sizeof(void *) == 4 ? 6 : 8;
    memcpy(detail, &cb, 4);
    memcpy((uint8_t *)detail + 4, path, strlen(path) + 1);
    if (devinfo != NULL) {
        memset(devinfo->ClassGuid.Data4, 0, 8);
        devinfo->DevInst = 1;
        devinfo->Reserved = 0;
    }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiGetDeviceInstanceIdA(
    void *devset, const SP_DEVINFO_DATA_T *devinfo, char *buf,
    DWORD size, DWORD *required) {
    (void)devset; (void)devinfo;
    char *id = "USB\\VID_2E17&PID_A001\\FakeADB001";
    DWORD need = (DWORD)strlen(id) + 1;
    if (required) *required = need;
    if (buf == NULL || size < need) { SetLastError(122); return FALSE; }
    memcpy(buf, id, need);
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiOpenDeviceInterfaceA(
    void *devset, const char *path, DWORD flags, SP_DEVICE_INTERFACE_DATA_T *iface) {
    (void)devset; (void)path; (void)flags;
    if (iface) { iface->Flags = 1; iface->Reserved = 0; memset(&iface->InterfaceClassGuid, 0, 16); }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiEnumDeviceInfo(
    void *devset, DWORD index, SP_DEVINFO_DATA_T *devinfo) {
    (void)devset;
    if (index != 0 || devinfo == NULL) {
        SetLastError(259);
        return FALSE;
    }
    devinfo->DevInst = 1;
    devinfo->Reserved = 0;
    memset(&devinfo->ClassGuid, 0, sizeof(devinfo->ClassGuid));
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI SetupDiGetDeviceRegistryPropertyA(
    void *devset, const SP_DEVINFO_DATA_T *devinfo, DWORD property,
    DWORD *regtype, BYTE *buf, DWORD size, DWORD *required) {
    (void)devset; (void)devinfo; (void)property; (void)regtype; (void)buf; (void)size;
    if (required) *required = 0;
    SetLastError(13); /* ERROR_INVALID_DATA */
    return FALSE;
}

__declspec(dllexport) BOOL WINAPI SetupDiGetDeviceRegistryPropertyW(
    void *devset, const SP_DEVINFO_DATA_T *devinfo, DWORD property,
    DWORD *regtype, BYTE *buf, DWORD size, DWORD *required) {
    return SetupDiGetDeviceRegistryPropertyA(devset, devinfo, property, regtype, buf, size, required);
}
