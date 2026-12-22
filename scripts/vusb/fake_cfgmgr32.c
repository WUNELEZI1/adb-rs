/* Minimal cfgmgr32 shim: Wine's builtin lacks CM_Get_DevNode_PropertyW. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <string.h>
#include <string.h>


__declspec(dllexport) uint32_t WINAPI CM_Get_Parent(uint32_t *parent, uint32_t dev, uint32_t flags) {
    (void)parent; (void)dev; (void)flags;
    return 13; /* CR_NO_SUCH_DEVNODE */
}

__declspec(dllexport) uint32_t WINAPI CM_Get_DevNode_PropertyW(
    uint32_t dev, const void *key, uint32_t *prop_type, uint8_t *buf,
    uint32_t *buf_size, uint32_t flags) {
    (void)key; (void)flags;
    wchar_t serial[256];
    DWORD n = GetEnvironmentVariableW(L"ADB_FAKE_USB_SERIAL", serial, 256);
    if (dev != 1 || n == 0 || n >= 256) return 2; /* CR_NO_SUCH_VALUE */
    uint32_t need = (n + 1) * sizeof(wchar_t);
    if (prop_type) *prop_type = 0x001F; /* DEVPROP_TYPE_STRING */
    if (buf == NULL || buf_size == NULL || *buf_size < need) {
        if (buf_size) *buf_size = need;
        return 26; /* CR_BUFFER_SMALL */
    }
    memcpy(buf, serial, need);
    *buf_size = need;
    return 0; /* CR_SUCCESS */
}

/* ---- APIs imported by the official adb.exe Windows backend ---- */

static void vir_path_w(wchar_t *out, DWORD cap) {
    DWORD n = GetEnvironmentVariableW(L"ADB_FAKE_USB_PATH", out, cap);
    if (n == 0 || n >= cap) {
        wcscpy(out, L"C:\\fakeusb\\usb#vid_2e17&pid_a001#FakeADB001");
    }
}

__declspec(dllexport) uint32_t WINAPI CM_Get_DevNode_Registry_PropertyA(
    uint32_t dev, uint32_t prop, uint32_t *regtype, void *buf,
    uint32_t *size, uint32_t flags) {
    (void)dev; (void)prop; (void)regtype; (void)buf; (void)size; (void)flags;
    return 2; /* CR_NO_SUCH_VALUE */
}

__declspec(dllexport) uint32_t WINAPI CM_Get_Device_IDA(
    uint32_t dev, char *buf, uint32_t len, uint32_t flags) {
    (void)dev; (void)flags;
    const char *id = "USB\\VID_2E17&PID_A001\\FakeADB001";
    uint32_t need = (uint32_t)strlen(id) + 1;
    if (buf == NULL || len < need) return 26;
    memcpy(buf, id, need);
    return 0;
}

__declspec(dllexport) uint32_t WINAPI CM_Get_Device_Interface_List_SizeW(
    uint32_t *len, const void *guid, const wchar_t *devid, uint32_t flags) {
    (void)guid; (void)devid; (void)flags;
    wchar_t path[512];
    if (len == NULL) return 13;
    vir_path_w(path, 512);
    *len = (uint32_t)(wcslen(path) + 2);
    SetLastError(0);
    return 0;
}

__declspec(dllexport) uint32_t WINAPI CM_Get_Device_Interface_ListW(
    const void *guid, const wchar_t *devid, wchar_t *buf, uint32_t len,
    uint32_t flags) {
    (void)guid; (void)devid; (void)flags;
    wchar_t path[512];
    vir_path_w(path, 512);
    uint32_t need = (uint32_t)(wcslen(path) + 1);
    if (buf == NULL || len < need) return 26;
    wcscpy(buf, path);
    if (len > need) buf[need] = 0; /* MULTI_SZ double NUL */
    SetLastError(0);
    return 0;
}

__declspec(dllexport) uint32_t WINAPI CM_Locate_DevNodeA(
    uint32_t *dev, const char *id, uint32_t flags) {
    (void)id; (void)flags;
    if (dev) *dev = 1;
    return 0;
}
