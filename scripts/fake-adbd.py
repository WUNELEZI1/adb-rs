#!/usr/bin/env python3
"""Fake ADB daemon for testing `adb-rs` without hardware.

Speaks enough of the wire protocol to drive the real client end-to-end over a
plain TCP socket (USB transport is not involved, the daemon protocol is the
same either way):

  * CNXN handshake with a configurable feature banner.
  * `sync:` service -- STAT, STA2, SEND, SND2 (with optional LZ4 payloads),
    RECV, RCV2 (with optional LZ4 payloads), LIST, LIS2 and QUIT.
  * `shell:` / `shell,v2:` services -- a tiny stub shell that understands
    `echo`, `true`, `false`, `exit N`, `pwd` and `id`; anything else exits 127
    with a "not found" on stderr, like a real shell would. `pm install`,
    `pm install-create`, `pm install-write` (reads Shell-v2 Stdin frames until
    CloseStdin) and `pm install-commit` answer Success so `adb install` and
    `adb install-multiple` can be exercised end-to-end.

It is deliberately dependency-free apart from the optional `lz4` package,
which is only needed to exercise `-z lz4` transfers (`pip install lz4`).
Without it the `sendrecv_v2_lz4` feature is dropped from the banner so the
client falls back to uncompressed transfers.

Usage:
    python3 scripts/fake-adbd.py --port 0 --root /tmp/fake-root
    # -> prints: listening on 127.0.0.1:<port> root=/tmp/fake-root

`--port 0` lets the OS pick a free port, which is how the Rust integration
tests in `tests/e2e.rs` run in parallel without colliding.
"""
import argparse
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
SYNC_FLAG_LZ4 = 0x2

DEFAULT_FEATURES = [
    "cmd",
    "shell_v2",
    "stat_v2",
    "ls_v2",
    "sendrecv_v2",
    "sendrecv_v2_lz4",
]

try:
    import lz4.frame as lz4_frame
except ImportError:  # pragma: no cover - depends on the host
    lz4_frame = None


def checksum(data):
    return sum(data) & 0xFFFFFFFF


class Conn:
    """One TCP connection, with optional message tracing."""

    def __init__(self, sock, log):
        self.sock = sock
        self.log = log

    def recv_exact(self, n):
        buf = b""
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("peer closed")
            buf += chunk
        return buf

    def read_msg(self):
        cmd, a0, a1, length, csum, magic = struct.unpack("<6I", self.recv_exact(24))
        data = self.recv_exact(length) if length else b""
        if magic != (cmd ^ 0xFFFFFFFF):
            raise ValueError("bad magic")
        if csum != checksum(data):
            raise ValueError("bad checksum")
        self.log(f"<- cmd={cmd:08x} a0={a0} a1={a1} len={length}")
        return cmd, a0, a1, data

    def send_msg(self, cmd, a0, a1, data=b""):
        magic = cmd ^ 0xFFFFFFFF
        header = struct.pack("<6I", cmd, a0, a1, len(data), checksum(data), magic)
        self.sock.sendall(header + data)

    def send_wrte(self, dev_id, host_id, data, maxdata):
        """Send `data` to the host, split into WRTEs capped by its maxdata."""
        cap = max(1, min(maxdata or SYNC_DATA_MAX, 256 * 1024))
        for start in range(0, len(data), cap):
            self.send_msg(A_WRTE, dev_id, host_id, data[start : start + cap])


def sync_frame(msg_id, payload):
    return msg_id + struct.pack("<I", len(payload)) + payload


def send_sync_fail(conn, dev_id, host_id, msg, maxdata):
    body = msg.encode()
    conn.send_wrte(dev_id, host_id, b"FAIL" + struct.pack("<I", len(body)) + body, maxdata)


def send_sync_ok(conn, dev_id, host_id, maxdata):
    conn.send_wrte(dev_id, host_id, b"OKAY" + struct.pack("<I", 0), maxdata)


def stat_v2_payload(st):
    """`sync_stat_v2`: error, dev, ino, mode, nlink, uid, gid, size, atime, mtime, ctime."""
    return struct.pack(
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


def rel_path(root, path):
    return os.path.join(root, path.lstrip("/"))


def serve_sync(conn, dev_id, host_id, root, maxdata, log):
    buf = b""
    send_file = None
    flags = 0
    decoder = None
    setup = None  # "SND2" -> 12-byte setup follows, "RCV2" -> 8-byte flags follow
    current_path = ""

    while True:
        cmd, a0, a1, data = conn.read_msg()
        if cmd == A_CLSE:
            log("CLSE (stream)")
            return
        if cmd != A_WRTE:
            # OKAY credit replies and anything else are not part of the sync stream.
            continue
        # Real adbd returns a fresh window for every consumed packet; without it
        # the client stalls once its initial credit is spent.
        conn.send_msg(A_OKAY, dev_id, host_id)
        buf += data

        while True:
            if setup == "SND2":
                if len(buf) < 12:
                    break
                mode, flags = struct.unpack("<II", buf[4:12])
                buf = buf[12:]
                setup = None
                log(f"SND2 setup mode={mode:o} flags={flags}")
                continue

            if setup == "RCV2":
                if len(buf) < 8:
                    break
                if buf[:4] != b"RCV2":
                    log(f"expected RCV2 flags, got {buf[:4]!r}")
                    return
                flags = struct.unpack("<I", buf[4:8])[0]
                buf = buf[8:]
                setup = None
                log(f"RCV2 flags={flags} path={current_path}")
                full = rel_path(root, current_path)
                if not os.path.isfile(full):
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)
                    continue
                with open(full, "rb") as fh:
                    content = fh.read()
                if flags & SYNC_FLAG_LZ4:
                    if lz4_frame is None:
                        send_sync_fail(conn, dev_id, host_id, "lz4 unavailable", maxdata)
                        continue
                    content = lz4_frame.compress(
                        content,
                        block_size=lz4_frame.BLOCKSIZE_MAX64KB,
                        block_linked=True,
                        content_checksum=False,
                        block_checksum=False,
                        store_size=False,
                    )
                out = bytearray()
                for start in range(0, len(content), SYNC_DATA_MAX):
                    piece = content[start : start + SYNC_DATA_MAX]
                    out += sync_frame(b"DATA", piece)
                out += b"DONE" + struct.pack("<I", 0)
                conn.send_wrte(dev_id, host_id, bytes(out), maxdata)
                flags = 0
                continue

            if len(buf) < 8:
                break
            msg_id = buf[:4]
            length = struct.unpack("<I", buf[4:8])[0]
            if msg_id == b"DONE":
                # DONE carries the mtime in the length field and has no payload.
                buf = buf[8:]
                payload = b""
            else:
                if len(buf) < 8 + length:
                    break
                payload = buf[8 : 8 + length]
                buf = buf[8 + length :]

            if msg_id == b"STAT":
                path = payload.rstrip(b"\0").decode(errors="replace")
                full = rel_path(root, path)
                log(f"STAT {path}")
                if os.path.exists(full):
                    st = os.stat(full)
                    body = struct.pack("<4I", st.st_mode, st.st_size, int(st.st_mtime), 0)
                    conn.send_wrte(dev_id, host_id, b"STAT" + body, maxdata)
                else:
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)

            elif msg_id == b"STA2":
                path = payload.decode(errors="replace").rstrip("\0")
                full = rel_path(root, path)
                log(f"STA2 {path}")
                if os.path.exists(full):
                    st = os.stat(full)
                    conn.send_wrte(
                        dev_id, host_id, b"STA2" + stat_v2_payload(st), maxdata
                    )
                else:
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)

            elif msg_id in (b"SEND", b"SND2"):
                spec = payload.decode(errors="replace")
                path = spec.rsplit(",", 1)[0]
                full = rel_path(root, path)
                os.makedirs(os.path.dirname(full), exist_ok=True)
                send_file = open(full, "wb")
                flags = 0
                decoder = None
                log(f"{msg_id.decode()} {path}")
                if msg_id == b"SND2":
                    setup = "SND2"
                else:
                    flags = 0

            elif msg_id == b"DATA":
                if send_file is not None:
                    if flags & SYNC_FLAG_LZ4:
                        if decoder is None:
                            if lz4_frame is None:
                                raise RuntimeError("lz4 payload but python lz4 is missing")
                            decoder = lz4_frame.LZ4FrameDecompressor()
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
                send_sync_ok(conn, dev_id, host_id, maxdata)

            elif msg_id == b"RECV":
                path = payload.decode(errors="replace").rstrip("\0")
                log(f"RECV {path}")
                full = rel_path(root, path)
                if os.path.isfile(full):
                    with open(full, "rb") as fh:
                        content = fh.read()
                    out = bytearray()
                    for start in range(0, len(content), SYNC_DATA_MAX):
                        out += sync_frame(b"DATA", content[start : start + SYNC_DATA_MAX])
                    out += b"DONE" + struct.pack("<I", 0)
                    conn.send_wrte(dev_id, host_id, bytes(out), maxdata)
                else:
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)

            elif msg_id == b"RCV2":
                current_path = payload.decode(errors="replace").rstrip("\0")
                setup = "RCV2"
                flags = 0

            elif msg_id == b"LIST":
                path = payload.decode(errors="replace").rstrip("\0")
                log(f"LIST {path}")
                full = rel_path(root, path)
                if os.path.isdir(full):
                    out = bytearray()
                    for name in [".", ".."] + sorted(os.listdir(full)):
                        st = os.stat(os.path.join(full, name))
                        nb = name.encode()
                        out += b"DENT" + struct.pack(
                            "<4I", st.st_mode, st.st_size & 0xFFFFFFFF, int(st.st_mtime), len(nb)
                        ) + nb
                    out += b"DONE" + b"\0" * 16
                    conn.send_wrte(dev_id, host_id, bytes(out), maxdata)
                else:
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)

            elif msg_id == b"LIS2":
                path = payload.decode(errors="replace").rstrip("\0")
                log(f"LIS2 {path}")
                full = rel_path(root, path)
                if os.path.isdir(full):
                    out = bytearray()
                    for name in [".", ".."] + sorted(os.listdir(full)):
                        st = os.stat(os.path.join(full, name))
                        nb = name.encode()
                        out += (
                            b"DNT2"
                            + stat_v2_payload(st)
                            + struct.pack("<I", len(nb))
                            + nb
                        )
                    out += b"DONE" + b"\0" * 72
                    conn.send_wrte(dev_id, host_id, bytes(out), maxdata)
                else:
                    send_sync_fail(conn, dev_id, host_id, "no such file", maxdata)

            elif msg_id == b"QUIT":
                log("QUIT")
                send_sync_ok(conn, dev_id, host_id, maxdata)
                return

            else:
                log(f"unsupported sync id {msg_id!r}")


def run_shell_command(command):
    """Evaluate the stub shell's tiny command set -> (stdout, stderr, code)."""
    cmd = command.strip()
    if not cmd:
        return b"", b"", 0
    if cmd == "true":
        return b"", b"", 0
    if cmd == "false":
        return b"", b"", 1
    if cmd.startswith("exit"):
        rest = cmd[4:].strip()
        try:
            return b"", b"", int(rest) & 0xFF
        except ValueError:
            return b"", b"", 1
    if cmd.startswith("echo "):
        rest = cmd[5:]
        if rest.startswith("-n "):
            return rest[3:].encode(), b"", 0
        return (rest + "\n").encode(), b"", 0
    if cmd == "pwd":
        return b"/\n", b"", 0
    if cmd == "id":
        return b"uid=0(root) gid=0(root)\n", b"", 0
    first = cmd.split()[0]
    return b"", f"sh: {first}: not found\n".encode(), 127


def recv_shell_stdin(conn, dev_id, host_id, log):
    """Collect Shell-v2 Stdin frames until CloseStdin and return the bytes."""
    buf = b""
    out = bytearray()
    while True:
        cmd, a0, a1, data = conn.read_msg()
        if cmd == A_CLSE:
            return bytes(out)
        if cmd != A_WRTE:
            continue
        conn.send_msg(A_OKAY, dev_id, host_id)
        buf += data
        while len(buf) >= 5:
            fid = buf[0]
            length = struct.unpack("<I", buf[1:5])[0]
            if len(buf) < 5 + length:
                break
            payload = buf[5 : 5 + length]
            buf = buf[5 + length :]
            if fid == 0:  # Stdin
                out.extend(payload)
            elif fid == 4:  # CloseStdin
                log(f"stdin closed after {len(out)} bytes")
                return bytes(out)


def serve_shell(conn, dev_id, host_id, service, maxdata, log):
    command = service.split(":", 1)[1] if ":" in service else ""
    is_v2 = service.startswith("shell,v2")
    out, err, code = b"", b"", 0

    if is_v2 and command.startswith("pm install-write"):
        data = recv_shell_stdin(conn, dev_id, host_id, log)
        log(f"pm install-write streamed {len(data)} bytes")
        out = f"Success: streamed {len(data)} bytes\n".encode()
    elif command.startswith("pm install-create"):
        out = b"Success: created install session [1]\n"
    elif command.startswith("pm install-commit"):
        out = b"Success\n"
    elif command.startswith("pm install"):
        out = b"Success\n"
    else:
        out, err, code = run_shell_command(command)
    log(f"shell {command!r} -> exit {code}")

    if is_v2:
        def frame(fid, payload):
            return bytes([fid]) + struct.pack("<I", len(payload)) + payload

        stream = b""
        if out:
            stream += frame(1, out)  # Stdout
        if err:
            stream += frame(2, err)  # Stderr
        stream += frame(3, bytes([code & 0xFF]))  # Exit
        conn.send_wrte(dev_id, host_id, stream, maxdata)
    else:
        conn.send_wrte(dev_id, host_id, out + err, maxdata)

    # Closing the device side ends the stream; the host acknowledges with a CLSE.
    conn.send_msg(A_CLSE, dev_id, host_id)


def handle(sock, addr, root, features, log):
    conn = Conn(sock, log)
    try:
        cmd, a0, a1, data = conn.read_msg()
        if cmd != A_CNXN:
            log(f"expected CNXN, got {cmd:08x}")
            return
        maxdata = a1 or 256 * 1024
        log(f"CNXN from {addr} maxdata={maxdata}: {data[:96]!r}")
        banner = (
            b"device::ro.product.name=fake;ro.product.model=stub;"
            b"ro.product.device=stub;features=" + ",".join(features).encode()
        )
        conn.send_msg(A_CNXN, A_VERSION, 4096, banner)

        dev_id = 0
        while True:
            cmd, a0, a1, data = conn.read_msg()
            if cmd == A_OPEN:
                dev_id += 1
                host_id = a0
                service = data.rstrip(b"\0").decode(errors="replace")
                log(f"OPEN {service!r} host_id={host_id} dev_id={dev_id}")
                if service.startswith("sync:"):
                    conn.send_msg(A_OKAY, dev_id, host_id)
                    serve_sync(conn, dev_id, host_id, root, maxdata, log)
                elif service.startswith("shell"):
                    conn.send_msg(A_OKAY, dev_id, host_id)
                    serve_shell(conn, dev_id, host_id, service, maxdata, log)
                else:
                    conn.send_msg(A_CLSE, 0, host_id)
            elif cmd == A_CLSE:
                # A stream closed, but the transport stays up: adbd keeps the TCP
                # connection for the next OPEN.
                log("CLSE (transport)")
                continue
            elif cmd == A_WRTE:
                # Leftover stdin frames (CloseStdin) after a service already ended.
                continue
    except EOFError:
        log("peer closed")
    except Exception as exc:  # noqa: BLE001 - diagnostic stub
        log(f"error: {exc!r}")
    finally:
        sock.close()


def main():
    parser = argparse.ArgumentParser(description="Fake ADB daemon for adb-rs tests")
    parser.add_argument("--port", type=int, default=5555, help="0 picks a free port")
    parser.add_argument("--root", default="/tmp/fake-adbd-root", help="directory backing device paths")
    parser.add_argument(
        "--features",
        default=",".join(DEFAULT_FEATURES),
        help="comma-separated feature banner",
    )
    parser.add_argument("--log-file", default=None, help="append message traces to this file")
    parser.add_argument("--verbose", action="store_true", help="print message traces to stdout")
    args = parser.parse_args()

    os.makedirs(args.root, exist_ok=True)

    features = [f.strip() for f in args.features.split(",") if f.strip()]
    if "sendrecv_v2_lz4" in features and lz4_frame is None:
        features.remove("sendrecv_v2_lz4")

    log_fh = open(args.log_file, "a", buffering=1) if args.log_file else None

    def log(msg):
        line = f"[{time.strftime('%H:%M:%S')}] {msg}\n"
        if log_fh is not None:
            log_fh.write(line)
        if args.verbose:
            sys.stdout.write(line)
            sys.stdout.flush()

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", args.port))
    srv.listen(8)
    port = srv.getsockname()[1]
    print(f"listening on 127.0.0.1:{port} root={args.root}", flush=True)

    while True:
        conn, addr = srv.accept()
        conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        threading.Thread(
            target=handle, args=(conn, addr, args.root, features, log), daemon=True
        ).start()


if __name__ == "__main__":
    main()
