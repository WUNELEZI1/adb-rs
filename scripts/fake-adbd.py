#!/usr/bin/env python3
"""Minimal ADB daemon stub.

Purpose: exercise the real Windows `adb-rs.exe` (running under wine) against a
TCP endpoint, so the Winsock path, thread handoff, file IO and the LZ4
sendrecv_v2 codec are all covered on Windows semantics. It speaks just enough of
the wire protocol to accept CNXN/OPEN, then implements STAT/SEND/RECV on top of
the sync service.

Usage:
    python3 fake_adbd.py 5555 /tmp/fake-adbd-root
"""
import os
import socket
import struct
import sys
import threading
import time

A_CNXN = 0x4E584E43
A_AUTH = 0x48545541
A_OPEN = 0x4E45504F
A_OKAY = 0x59414B4F
A_CLSE = 0x45534C43
A_WRTE = 0x45545257

A_VERSION = 0x01000001
SYNC_DATA_MAX = 64 * 1024


def checksum(data):
    return sum(data) & 0xFFFFFFFF


def recv_exact(conn, n):
    buf = b""
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            raise EOFError("peer closed")
        buf += chunk
    return buf


def read_msg(conn):
    cmd, a0, a1, length, csum, magic = struct.unpack("<6I", recv_exact(conn, 24))
    data = recv_exact(conn, length) if length else b""
    if magic != (cmd ^ 0xFFFFFFFF):
        raise ValueError("bad magic")
    if csum != checksum(data):
        raise ValueError("bad checksum")
    print(f"  <- cmd={cmd:08x} a0={a0} a1={a1} len={length}", flush=True)
    return cmd, a0, a1, data


def send_msg(conn, cmd, a0, a1, data=b""):
    magic = cmd ^ 0xFFFFFFFF
    header = struct.pack("<6I", cmd, a0, a1, len(data), checksum(data), magic)
    conn.sendall(header + data)


class SyncStream:
    """Consumes DATA payloads as a byte stream and parses sync messages."""

    def __init__(self):
        self.buf = b""

    def feed(self, data):
        self.buf += data

    def next_header(self):
        if len(self.buf) < 8:
            return None
        msg_id = self.buf[:4]
        length = struct.unpack("<I", self.buf[4:8])[0]
        if msg_id == b"DONE":
            # DONE carries the mtime in its length field and has no payload.
            self.buf = self.buf[8:]
            return msg_id, b""
        if len(self.buf) < 8 + length:
            return None
        payload = self.buf[8:8 + length]
        self.buf = self.buf[8 + length:]
        return msg_id, payload


def serve_sync(conn, local_id, remote_id, root, log):
    stream = SyncStream()
    send_file = None
    expect_setup = False
    flags = 0
    decoder = None
    while True:
        cmd, a0, a1, data = read_msg(conn)
        if cmd == A_CLSE:
            log("CLSE")
            return
        if cmd != A_WRTE:
            continue
        # Real adbd grants a fresh window for every consumed packet; without this
        # the client stalls once its initial credit is spent.
        send_msg(conn, A_OKAY, local_id, remote_id, b"")
        stream.feed(data)
        while True:
            if expect_setup:
                if len(stream.buf) < 12:
                    break
                mode, flags = struct.unpack("<II", stream.buf[4:12])
                stream.buf = stream.buf[12:]
                expect_setup = False
                log(f"SND2 setup mode={mode:o} flags={flags}")
                continue
            parsed = stream.next_header()
            if parsed is None:
                break
            msg_id, payload = parsed

            if msg_id == b"STAT":
                path = payload.rstrip(b"\0").decode(errors="replace")
                full = os.path.join(root, path.lstrip("/"))
                log(f"STAT {path}")
                if os.path.exists(full):
                    st = os.stat(full)
                    body = struct.pack("<4I", st.st_mode, st.st_size, int(st.st_mtime), 0)
                    send_msg(conn, A_WRTE, remote_id, local_id, b"STAT" + body)
                else:
                    send_msg(conn, A_WRTE, remote_id, local_id,
                             b"FAIL" + struct.pack("<I", 12) + b"no such file")

            elif msg_id == b"STA2":
                path = payload.decode(errors="replace").rstrip("\0")
                full = os.path.join(root, path.lstrip("/"))
                log(f"STA2 {path}")
                if os.path.exists(full):
                    st = os.stat(full)
                    body = struct.pack(
                        "<IQQIIIIQQQQ",
                        0,
                        st.st_dev,
                        st.st_ino,
                        st.st_mode,
                        st.st_nlink,
                        st.st_uid,
                        st.st_gid,
                        st.st_size,
                        int(st.st_atime),
                        int(st.st_mtime),
                        int(st.st_ctime),
                    )
                    send_msg(conn, A_WRTE, remote_id, local_id, b"STA2" + body)
                else:
                    send_msg(conn, A_WRTE, remote_id, local_id,
                             b"FAIL" + struct.pack("<I", 12) + b"no such file")

            elif msg_id in (b"SEND", b"SND2"):
                spec = payload.decode(errors="replace")
                path = spec.rsplit(",", 1)[0]
                full = os.path.join(root, path.lstrip("/"))
                os.makedirs(os.path.dirname(full), exist_ok=True)
                send_file = open(full, "wb")
                decoder = None
                log(f"{msg_id.decode()} {path}")
                if msg_id == b"SND2":
                    expect_setup = True

            elif msg_id == b"DATA":
                if send_file is not None:
                    if flags & 2:
                        if decoder is None:
                            import lz4.frame
                            decoder = lz4.frame.LZ4FrameDecompressor()
                        send_file.write(decoder.decompress(payload))
                    else:
                        send_file.write(payload)
                    log(f"DATA {len(payload)} bytes (flags={flags})")

            elif msg_id == b"DONE":
                log("DONE")
                if send_file is not None:
                    send_file.close()
                    send_file = None
                    if decoder is not None:
                        log(f"lz4 frame complete: {decoder.eof}")
                        decoder = None
                send_msg(conn, A_WRTE, remote_id, local_id,
                         b"OKAY" + struct.pack("<I", 0))

            elif msg_id == b"QUIT":
                log("QUIT")
                send_msg(conn, A_WRTE, remote_id, local_id,
                         b"OKAY" + struct.pack("<I", 0))
                return

            else:
                log(f"unsupported sync id {msg_id!r}")


def handle(conn, addr, root, log):
    try:
        cmd, a0, a1, data = read_msg(conn)
        if cmd != A_CNXN:
            log(f"expected CNXN, got {cmd:08x}")
            return
        log(f"CNXN from {addr}: {data[:80]!r}")
        banner = b"device::ro.product.name=fake;ro.product.model=stub;ro.product.device=stub;features=cmd,shell_v2,stat_v2,ls_v2,sendrecv_v2,sendrecv_v2_lz4"
        send_msg(conn, A_CNXN, A_VERSION, 4096, banner)

        while True:
            cmd, a0, a1, data = read_msg(conn)
            if cmd == A_OPEN:
                service = data.rstrip(b"\0").decode(errors="replace")
                log(f"OPEN {service!r}")
                if service.startswith("sync:"):
                    send_msg(conn, A_OKAY, 1, a0, b"")
                    serve_sync(conn, 1, a0, root, log)
                else:
                    send_msg(conn, A_CLSE, 0, a0, b"")
            elif cmd == A_CLSE:
                # A stream closed, but the transport stays up: adbd keeps the TCP
                # connection for the next OPEN. Returning here would make the host
                # reuse a dead socket on the next push.
                log("CLSE (stream)")
                continue
    except EOFError:
        log("peer closed")
    except Exception as exc:  # noqa: BLE001 - diagnostic stub
        log(f"error: {exc}")
    finally:
        conn.close()


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 5555
    root = sys.argv[2] if len(sys.argv) > 2 else "/tmp/fake-adbd-root"
    os.makedirs(root, exist_ok=True)

    def log(msg):
        print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(4)
    log(f"listening on 127.0.0.1:{port}, root={root}")
    while True:
        conn, addr = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        threading.Thread(target=handle, args=(conn, addr, root, log), daemon=True).start()


if __name__ == "__main__":
    main()
