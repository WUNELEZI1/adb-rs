#!/usr/bin/env python3
"""Transparent ADB tap: listen :6555 -> forward to :5555, log 24-byte frames.

Usage: python3 tap.py [listen_port] [target_port]
Logs one line per frame: direction, command, arg0, arg1, len, crc, first bytes.
"""
import socket
import struct
import sys
import threading
import zlib
from datetime import datetime

LISTEN = int(sys.argv[1]) if len(sys.argv) > 1 else 6555
TARGET = int(sys.argv[2]) if len(sys.argv) > 2 else 5555

NAMES = {
    0x4E584E43: "CNXN", 0x48545541: "AUTH", 0x4E45504F: "OPEN",
    0x59414B4F: "OKAY", 0x4C494146: "FAIL", 0x45545257: "WRTE",
    0x45534C43: "CLSE", 0x594E4353: "SYNC",
}
LOG_LOCK = threading.Lock()


def log(msg):
    with LOG_LOCK:
        print(f"{datetime.now().strftime('%H:%M:%S.%f')[:-3]} {msg}", flush=True)


def pump(src, dst, label):
    """Forward bytes, parsing frames for logging. Emits exact bytes onward."""
    buf = bytearray()
    while True:
        try:
            chunk = src.recv(65536)
        except OSError:
            break
        if not chunk:
            break
        buf += chunk
        while len(buf) >= 24:
            cmd, a0, a1, ln, crc, magic = struct.unpack("<6I", buf[:24])
            if magic != (cmd ^ 0xFFFFFFFF):
                log(f"{label} !! bad magic: {bytes(buf[:24]).hex()}")
                buf.clear()
                break
            total = 24 + ln
            if len(buf) < total:
                break
            payload = bytes(buf[24:total])
            name = NAMES.get(cmd, hex(cmd))
            crc_ok = zlib.crc32(payload) & 0xFFFFFFFF == crc
            detail = ""
            if name in ("CNXN", "AUTH", "OPEN", "FAIL"):
                detail = " " + repr(payload[:400])
            elif name == "WRTE":
                detail = f" {payload[:120]!r}"
            log(f"{label} {name:5s} a0={a0:<3d} a1={a1:<3d} len={ln:<6d} crc={'ok' if crc_ok else 'BAD'}{detail}")
            buf = buf[total:]
        try:
            dst.sendall(chunk)
        except OSError:
            break
    try:
        dst.shutdown(socket.SHUT_WR)
    except OSError:
        pass


def handle(client):
    try:
        upstream = socket.create_connection(("127.0.0.1", TARGET))
    except OSError as e:
        log(f"upstream connect failed: {e}")
        client.close()
        return
    log(f"--- connection opened (client {client.getpeername()}) ---")
    t1 = threading.Thread(target=pump, args=(client, upstream, "C->D"), daemon=True)
    t2 = threading.Thread(target=pump, args=(upstream, client, "D->C"), daemon=True)
    t1.start(); t2.start()
    t1.join(); t2.join()
    log("--- connection closed ---")
    client.close(); upstream.close()


def main():
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", LISTEN))
    srv.listen(8)
    log(f"tap listening on {LISTEN} -> {TARGET}")
    while True:
        c, _ = srv.accept()
        threading.Thread(target=handle, args=(c,), daemon=True).start()


if __name__ == "__main__":
    main()
