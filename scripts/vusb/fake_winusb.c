/*
 * Virtual USB (WinUSB API) transport shim for testing adb-rs.exe under Wine.
 *
 * A Linux simulator listens on ADB_FAKE_USB_PORT. Each WinUsb_Initialize()
 * opens a TCP connection and reads a text descriptor header; WinUsb_ReadPipe
 * and WinUsb_WritePipe then exchange length-prefixed bulk packets. This lets
 * the real Windows binary exercise its WinUSB code path without kernel USB.
 */
#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    SOCKET s;
    CRITICAL_SECTION send_lock;
    uint8_t iface[9];
    struct {
        int32_t type;
        uint8_t id;
        uint16_t mps;
        uint8_t interval;
    } pipes[8];
    uint8_t num_pipes;
    DWORD timeout_ms;
    int aborted;
} FakeUsb;

typedef struct {
    uint32_t cbSize; /* ignored by shim */
} WinUsbDummy;


static SOCKET dial(uint16_t port, DWORD timeout_ms) {
    SOCKET s = socket(AF_INET, SOCK_STREAM, IPPROTO_TCP);
    if (s == INVALID_SOCKET) return s;
    DWORD tv = timeout_ms;
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, (const char *)&tv, sizeof(tv));
    setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, (const char *)&tv, sizeof(tv));
    struct sockaddr_in a;
    memset(&a, 0, sizeof(a));
    a.sin_family = AF_INET;
    a.sin_port = htons(port);
    a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(s, (struct sockaddr *)&a, sizeof(a)) != 0) {
        closesocket(s);
        return INVALID_SOCKET;
    }
    return s;
}

static int recv_exact(SOCKET s, uint8_t *buf, int n) {
    int got = 0;
    while (got < n) {
        int r = recv(s, (char *)buf + got, n - got, 0);
        if (r <= 0) return -1;
        got += r;
    }
    return 0;
}

static int send_exact(SOCKET s, const uint8_t *buf, int n) {
    int sent = 0;
    while (sent < n) {
        int r = send(s, (const char *)buf + sent, n - sent, 0);
        if (r <= 0) return -1;
        sent += r;
    }
    return 0;
}

static int read_line(SOCKET s, char *out, int cap) {
    int i = 0;
    while (i < cap - 1) {
        char c;
        if (recv_exact(s, (uint8_t *)&c, 1) != 0) return -1;
        if (c == '\n') break;
        out[i++] = c;
    }
    out[i] = 0;
    return i;
}

__declspec(dllexport) BOOL WINAPI WinUsb_Initialize(HANDLE dev, void **out) {
    (void)dev;
    if (out == NULL) { SetLastError(87); return FALSE; }
    *out = NULL;
    char port_buf[16];
    DWORD n = GetEnvironmentVariableA("ADB_FAKE_USB_PORT", port_buf, sizeof(port_buf));
    if (n == 0) { SetLastError(2); return FALSE; }
    uint16_t port = (uint16_t)atoi(port_buf);
    if (port == 0) { SetLastError(87); return FALSE; }
    SOCKET s = dial(port, 2000);
    if (s == INVALID_SOCKET) { SetLastError(1167); return FALSE; }

    char line[256];
    if (read_line(s, line, sizeof(line)) < 0) { closesocket(s); SetLastError(1167); return FALSE; }
    int cls = 0, sub = 0, proto = 0, npipes = 0;
    if (sscanf(line, "VUSB1 %d %d %d %d", &cls, &sub, &proto, &npipes) != 4 || npipes > 8) {
        closesocket(s); SetLastError(31); return FALSE;
    }
    FakeUsb *h = (FakeUsb *)calloc(1, sizeof(FakeUsb));
    if (h == NULL) { closesocket(s); SetLastError(8); return FALSE; }
    h->s = s;
    h->timeout_ms = 5000;
    InitializeCriticalSection(&h->send_lock);
    h->iface[0] = 9;
    h->iface[1] = 4;
    h->iface[2] = 0;
    h->iface[3] = 0;
    h->iface[4] = (uint8_t)npipes;
    h->iface[5] = (uint8_t)cls;
    h->iface[6] = (uint8_t)sub;
    h->iface[7] = (uint8_t)proto;
    h->iface[8] = 0;
    h->num_pipes = (uint8_t)npipes;
    for (int i = 0; i < npipes; i++) {
        if (read_line(s, line, sizeof(line)) < 0) {
            DeleteCriticalSection(&h->send_lock); closesocket(s); free(h);
            SetLastError(1167); return FALSE;
        }
        int type = 0, id = 0, mps = 0, itv = 0;
        if (sscanf(line, "%d %d %d %d", &type, &id, &mps, &itv) != 4) {
            DeleteCriticalSection(&h->send_lock); closesocket(s); free(h);
            SetLastError(31); return FALSE;
        }
        h->pipes[i].type = type;
        h->pipes[i].id = (uint8_t)id;
        h->pipes[i].mps = (uint16_t)mps;
        h->pipes[i].interval = (uint8_t)itv;
    }
    *out = h;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_Free(void *handle) {
    FakeUsb *h = (FakeUsb *)handle;
    if (h == NULL) return TRUE;
    closesocket(h->s);
    DeleteCriticalSection(&h->send_lock);
    free(h);
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_QueryInterfaceSettings(
    void *handle, uint8_t alt, void *desc) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)alt;
    if (h == NULL || desc == NULL) { SetLastError(87); return FALSE; }
    memcpy(desc, h->iface, 9);
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_QueryPipe(
    void *handle, uint8_t alt, uint8_t idx, void *out) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)alt;
    if (h == NULL || out == NULL || idx >= h->num_pipes) {
        SetLastError(87);
        return FALSE;
    }
    /* WINUSB_PIPE_INFORMATION { int32 type; u8 id; u16 mps; u8 interval } */
    uint8_t *p = (uint8_t *)out;
    memcpy(p, &h->pipes[idx].type, 4);
    p[4] = h->pipes[idx].id;
    uint16_t mps = h->pipes[idx].mps;
    memcpy(p + 6, &mps, 2);
    p[8] = h->pipes[idx].interval;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_SetPipePolicy(
    void *handle, uint8_t pipe, uint32_t policy, uint32_t len, const void *value) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)pipe;
    if (h == NULL) { SetLastError(6); return FALSE; }
    if (policy == 3 && value != NULL && len >= 4) {
        DWORD ms = *(const uint32_t *)value;
        h->timeout_ms = ms;
        setsockopt(h->s, SOL_SOCKET, SO_RCVTIMEO, (const char *)&ms, sizeof(ms));
    }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_AbortPipe(void *handle, uint8_t pipe) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)pipe;
    if (h != NULL) {
        h->aborted = 1;
        shutdown(h->s, SD_BOTH);
    }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_ResetPipe(void *handle, uint8_t pipe) {
    (void)handle; (void)pipe;
    return TRUE;
}

static int send_frame(FakeUsb *h, const uint8_t *buf, uint32_t len) {
    uint8_t head[4];
    head[0] = (uint8_t)(len & 0xff);
    head[1] = (uint8_t)((len >> 8) & 0xff);
    head[2] = (uint8_t)((len >> 16) & 0xff);
    head[3] = (uint8_t)((len >> 24) & 0xff);
    if (send_exact(h->s, head, 4) != 0) return -1;
    if (len > 0 && send_exact(h->s, buf, (int)len) != 0) return -1;
    return 0;
}

static uint16_t out_mps(FakeUsb *h, uint8_t pipe) {
    for (uint8_t i = 0; i < h->num_pipes; i++) {
        if (h->pipes[i].id == pipe && h->pipes[i].type == 2) return h->pipes[i].mps;
    }
    return 512;
}

__declspec(dllexport) BOOL WINAPI WinUsb_WritePipe(
    void *handle, uint8_t pipe, const uint8_t *buf, uint32_t len,
    uint32_t *transferred, void *overlapped) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)overlapped;
    if (transferred) *transferred = 0;
    if (h == NULL) { SetLastError(6); return FALSE; }
    uint16_t mps = out_mps(h, pipe);
    if (mps == 0) mps = 512;
    int bad = 0;
    EnterCriticalSection(&h->send_lock);
    if (len == 0 || len <= mps) {
        /* One WinUSB transfer: keep the caller's (including adb-rs's) packet boundaries. */
        bad = send_frame(h, buf, len) != 0;
    } else {
        /* Larger buffers are split by the USB stack into max-packet transfers. */
        uint32_t off = 0;
        while (off < len && !bad) {
            uint32_t take = len - off;
            if (take > mps) take = mps;
            bad = send_frame(h, buf + off, take) != 0;
            off += take;
        }
        if (!bad && (len % mps) == 0) bad = send_frame(h, buf, 0) != 0;
    }
    LeaveCriticalSection(&h->send_lock);
    if (bad) { SetLastError(1167); return FALSE; }
    if (transferred) *transferred = len;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_ReadPipe(
    void *handle, uint8_t pipe, uint8_t *buf, uint32_t len,
    uint32_t *transferred, void *overlapped) {
    FakeUsb *h = (FakeUsb *)handle;
    (void)pipe; (void)overlapped;
    if (transferred) *transferred = 0;
    if (h == NULL) { SetLastError(6); return FALSE; }
    DWORD tv = h->timeout_ms ? h->timeout_ms : 1000;
    setsockopt(h->s, SOL_SOCKET, SO_RCVTIMEO, (const char *)&tv, sizeof(tv));
    uint8_t head[4];
    if (recv_exact(h->s, head, 4) != 0) {
        int e = WSAGetLastError();
        SetLastError((e == WSAETIMEDOUT || e == WSAEWOULDBLOCK) ? 121 : 1167);
        return FALSE;
    }
    uint32_t n = (uint32_t)head[0] | ((uint32_t)head[1] << 8) |
                 ((uint32_t)head[2] << 16) | ((uint32_t)head[3] << 24);
    if (n > len) {
        /* Drain the oversized packet to keep framing intact, then fail. */
        uint8_t sink[4096];
        uint32_t left = n;
        while (left > 0) {
            uint32_t take = left > sizeof(sink) ? sizeof(sink) : left;
            if (recv_exact(h->s, sink, (int)take) != 0) break;
            left -= take;
        }
        SetLastError(122);
        return FALSE;
    }
    if (n > 0 && recv_exact(h->s, buf, (int)n) != 0) {
        SetLastError(1167);
        return FALSE;
    }
    if (transferred) *transferred = n;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_GetAssociatedInterface(
    void *handle, uint8_t idx, void **out) {
    (void)handle; (void)idx;
    if (out) *out = NULL;
    SetLastError(50); /* ERROR_NOT_SUPPORTED */
    return FALSE;
}

BOOL WINAPI DllMain(HINSTANCE inst, DWORD reason, LPVOID reserved) {
    (void)inst; (void)reserved;
    if (reason == DLL_PROCESS_ATTACH) {
        WSADATA wsa;
        WSAStartup(MAKEWORD(2, 2), &wsa);
    }
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_GetCurrentAlternateSetting(
    void *handle, uint8_t *alt) {
    if (handle == NULL || alt == NULL) { SetLastError(87); return FALSE; }
    *alt = 0;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_GetDescriptor(
    void *handle, uint8_t desc_type, uint8_t index, uint16_t langid,
    uint8_t *buf, uint32_t len, uint32_t *transferred) {
    (void)handle; (void)langid;
    if (transferred) *transferred = 0;
    uint8_t tmp[256];
    uint32_t full = 0;
    if (desc_type == 1) { /* device descriptor */
        memset(tmp, 0, 18);
        tmp[0] = 18; tmp[1] = 1; tmp[2] = 0x00; tmp[3] = 0x02;
        tmp[7] = 64;
        tmp[8] = 0x17; tmp[9] = 0x2e;
        tmp[10] = 0x01; tmp[11] = 0xa0;
        tmp[16] = 1; /* iSerialNumber */
        tmp[17] = 1; /* bNumConfigurations */
        full = 18;
    } else if (desc_type == 0x0F) { /* BOS descriptor */
        uint8_t bos[5] = {5, 0x0F, 5, 0, 0};
        memcpy(tmp, bos, 5);
        full = 5;
    } else if (desc_type == 2) { /* configuration descriptor */
        FakeUsb *h = (FakeUsb *)handle;
        if (h == NULL) { SetLastError(6); return FALSE; }
        uint8_t *p = tmp;
        uint32_t total = 9 + 9 + 7u * h->num_pipes;
        /* config: 9 bytes */
        p[0] = 9; p[1] = 2; p[2] = (uint8_t)(total & 0xff); p[3] = (uint8_t)(total >> 8);
        p[4] = 1; p[5] = 1; p[6] = 0; p[7] = 0x80; p[8] = 25;
        p += 9;
        /* interface: 9 bytes, class/subclass/protocol from the simulator profile */
        p[0] = 9; p[1] = 4; p[2] = h->iface[2]; p[3] = h->iface[3];
        p[4] = h->iface[4]; p[5] = h->iface[5]; p[6] = h->iface[6];
        p[7] = h->iface[7]; p[8] = h->iface[8];
        p += 9;
        for (uint8_t i = 0; i < h->num_pipes; i++) {
            uint8_t attr = 0;
            if (h->pipes[i].type == 2) attr = 2;
            else if (h->pipes[i].type == 3) attr = 3;
            else if (h->pipes[i].type == 1) attr = 1;
            p[0] = 7; p[1] = 5; p[2] = h->pipes[i].id; p[3] = attr;
            p[4] = (uint8_t)(h->pipes[i].mps & 0xff);
            p[5] = (uint8_t)(h->pipes[i].mps >> 8);
            p[6] = h->pipes[i].interval;
            p += 7;
        }
        full = 9 + 9 + 7u * h->num_pipes;
    } else if (desc_type == 3) { /* string descriptor */
        if (index == 0) {
            uint8_t lang[4] = {4, 3, 0x09, 0x04};
            memcpy(tmp, lang, 4);
            full = 4;
        } else {
            char serial[64];
            DWORD sn = GetEnvironmentVariableA("ADB_FAKE_USB_SERIAL", serial, sizeof(serial));
            if (sn == 0) { strcpy(serial, "FakeADB001"); sn = 10; }
            if (sn > 100) sn = 100;
            tmp[0] = (uint8_t)(2 + 2 * sn); tmp[1] = 3;
            for (DWORD i = 0; i < sn; i++) { tmp[2 + 2 * i] = (uint8_t)serial[i]; tmp[3 + 2 * i] = 0; }
            full = 2 + 2 * (uint32_t)sn;
        }
    } else {
        SetLastError(87);
        return FALSE;
    }
    if (buf == NULL || len == 0) {
        SetLastError(122);
        if (transferred) *transferred = full;
        return FALSE;
    }
    uint32_t n = full < len ? full : len;
    memcpy(buf, tmp, n);
    if (transferred) *transferred = n;
    return TRUE;
}

__declspec(dllexport) BOOL WINAPI WinUsb_GetOverlappedResult(
    void *handle, void *overlapped, uint32_t *transferred, BOOL wait) {
    (void)handle; (void)overlapped; (void)wait;
    if (transferred) *transferred = 0;
    return TRUE;
}
