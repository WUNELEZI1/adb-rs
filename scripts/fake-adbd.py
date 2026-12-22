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
ADB_AUTH_TOKEN = 1
ADB_AUTH_SIGNATURE = 2
ADB_AUTH_RSAPUBLICKEY = 3

SYNC_DATA_MAX = 64 * 1024
SYNC_FLAG_LZ4 = 0x2
SYNC_FLAG_DRY_RUN = 0x80000000

DEFAULT_FEATURES = [
    "cmd",
    "shell_v2",
    "stat_v2",
    "ls_v2",
    "sendrecv_v2",
    "sendrecv_v2_lz4",
    "sendrecv_v2_dry_run_send",
    "fixed_push_symlink_timestamp",
    "apex",
    "track_app",
    "devicetracker_proto_format",
    "app_info",
    "server_status",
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
        self.skip_checksum = False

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
        # A_VERSION_SKIP_CHECKSUM (0x01000001+) allows checksum=0 after the
        # CNXN handshake; official adb sends 0 for every packet on such links.
        cnxn_skip = cmd == A_CNXN and a0 >= 0x01000001 and csum == 0
        if not self.skip_checksum and not cnxn_skip and csum != checksum(data):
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
    link_buf = None
    send_path = ""
    dry_run = False
    flags = 0
    decoder = None
    setup = None  # "SND2" -> 12-byte setup follows, "RCV2" -> 8-byte flags follow
    current_path = ""

    def begin_send(path, mode, fl, dry):
        nonlocal send_file, link_buf, send_path, dry_run, flags, decoder
        flags = fl & ~SYNC_FLAG_DRY_RUN
        dry_run = dry
        send_path = rel_path(root, path)
        decoder = None
        send_file = None
        link_buf = None
        log(f"send begin {path} mode={mode:o} flags={fl:#x} dry_run={dry}")
        if not dry:
            os.makedirs(os.path.dirname(send_path), exist_ok=True)
            if (mode & 0o170000) == 0o120000:
                link_buf = bytearray()
            else:
                send_file = open(send_path, "wb")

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
                mode, fl = struct.unpack("<II", buf[4:12])
                buf = buf[12:]
                setup = None
                log(f"SND2 setup mode={mode:o} flags={fl}")
                begin_send(current_path, mode, fl, bool(fl & SYNC_FLAG_DRY_RUN))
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
                done_mtime = length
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
                    body = struct.pack("<III", st.st_mode, st.st_size & 0xFFFFFFFF, int(st.st_mtime))
                else:
                    # AOSP do_lstat_v1 returns a zeroed struct on error (16 bytes total).
                    body = struct.pack("<III", 0, 0, 0)
                conn.send_wrte(dev_id, host_id, b"STAT" + body, maxdata)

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
                    # AOSP sync_stat_v2: fixed 72-byte struct with error=errno.
                    failed = struct.pack("<I", 2) + b"\0" * 64
                    conn.send_wrte(dev_id, host_id, b"STA2" + failed, maxdata)

            elif msg_id in (b"SEND", b"SND2"):
                spec = payload.decode(errors="replace")
                log(f"{msg_id.decode()} {spec}")
                if msg_id == b"SND2":
                    current_path = spec.rsplit(",", 1)[0]
                    setup = "SND2"
                else:
                    path, _, mode_s = spec.rpartition(",")
                    mode = int(mode_s or "0", 0)
                    begin_send(path, mode, 0, False)

            elif msg_id == b"DATA":
                plain = payload
                if flags & SYNC_FLAG_LZ4:
                    if decoder is None:
                        if lz4_frame is None:
                            raise RuntimeError("lz4 payload but python lz4 is missing")
                        decoder = lz4_frame.LZ4FrameDecompressor()
                    plain = decoder.decompress(payload)
                if link_buf is not None:
                    link_buf.extend(plain)
                elif send_file is not None:
                    send_file.write(plain)
                log(f"DATA {len(payload)} bytes (flags={flags}, dry_run={dry_run})")

            elif msg_id == b"DONE":
                log(f"DONE mtime={done_mtime}")
                if link_buf is not None:
                    if not dry_run:
                        target = bytes(link_buf).split(b"\0", 1)[0]
                        try:
                            os.unlink(send_path)
                        except FileNotFoundError:
                            pass
                        os.symlink(os.fsdecode(target), send_path)
                if send_file is not None:
                    send_file.close()
                    send_file = None
                if decoder is not None:
                    log(f"lz4 frame complete: {decoder.eof}")
                    decoder = None
                if not dry_run and send_path:
                    try:
                        os.utime(send_path, (done_mtime, done_mtime), follow_symlinks=False)
                    except OSError:
                        pass
                send_file = None
                link_buf = None
                send_path = ""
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

    is_stream_install = (
        " -S " in f" {command} "
        and (
            command.startswith("cmd package install")
            or command.startswith("pm install ")
            or command == "pm install"
        )
        and not command.startswith("pm install-write")
    )
    if is_v2 and (command.startswith("pm install-write") or is_stream_install):
        data = recv_shell_stdin(conn, dev_id, host_id, log)
        if command.startswith("pm install-write"):
            log(f"pm install-write streamed {len(data)} bytes")
        else:
            log(f"streamed install {len(data)} bytes: {command}")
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


def pb_varint(n):
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def pb_int(field, n):
    return pb_varint(field << 3) + pb_varint(n)


def pb_bytes(field, data):
    if isinstance(data, str):
        data = data.encode()
    return pb_varint((field << 3) | 2) + pb_varint(len(data)) + data


def track_app_payload():
    entry = (
        pb_int(1, 1234)
        + pb_int(2, 1)
        + pb_int(3, 1)
        + pb_bytes(4, "arm64")
        + pb_int(5, 10123)
        + pb_bytes(6, "com.example")
        + pb_bytes(7, "com.example")
        + pb_bytes(7, "com.example.extra")
        + pb_int(8, 0)
        + pb_int(9, 10123)
    )
    return pb_bytes(1, entry)


def serve_track_app(conn, dev_id, host_id, maxdata, log):
    payload = track_app_payload()
    frame = f"{len(payload):04x}".encode() + payload
    log(f"track-app frame {len(payload)} bytes")
    conn.send_wrte(dev_id, host_id, frame, maxdata)
    conn.send_msg(A_CLSE, dev_id, host_id)


def _load_verify_key(path):
    from cryptography.hazmat.primitives import serialization
    with open(path, "rb") as fh:
        data = fh.read()
    try:
        return serialization.load_pem_private_key(data, password=None).public_key()
    except Exception:
        return serialization.load_pem_public_key(data)


def _verify_adb_boring_ssl_signature(key, token, sig):
    """Verify exactly as BoringSSL RSA_verify(NID_sha1, token, 20, sig).

    BoringSSL treats the 20-byte AUTH token as an already-computed digest:
    PKCS#1 v1.5 block = 00 01 FF..FF 00 || SHA1 DigestInfo || token.
    """
    import hmac
    pub = key.public_key() if hasattr(key, "public_key") else key
    nums = pub.public_numbers()
    size = (nums.n.bit_length() + 7) // 8
    if len(sig) != size or len(token) != 20:
        return False
    m = pow(int.from_bytes(sig, "big"), nums.e, nums.n).to_bytes(size, "big")
    digest_info = bytes.fromhex("3021300906052b0e03021a05000414") + token
    pad_len = size - 3 - len(digest_info)
    if pad_len < 8:
        return False
    expected = b"\x00\x01" + b"\xff" * pad_len + b"\x00" + digest_info
    return hmac.compare_digest(m, expected)


def perform_auth(conn, mode, key_path, log):
    """Simulate adbd's AUTH handshake.

    mode=known   : accept only a signature from the configured RSA key.
    mode=approve : reject the first signature, accept a valid RSAPUBLICKEY
                   (equivalent to the user tapping "Allow USB debugging").
    """
    verify_key = _load_verify_key(key_path) if mode == "known" else None
    token = os.urandom(20)
    conn.send_msg(A_AUTH, ADB_AUTH_TOKEN, 0, token)
    log(f"AUTH sent token ({mode})")
    for _ in range(4):
        cmd, a0, a1, data = conn.read_msg()
        if cmd != A_AUTH:
            log(f"AUTH expected A_AUTH, got cmd={cmd:08x}")
            return False
        if a0 == ADB_AUTH_SIGNATURE:
            key = verify_key
            ok = False
            if key is not None:
                ok = _verify_adb_boring_ssl_signature(key, token, data)
            if ok:
                log("AUTH signature verified")
                return True
            log(f"AUTH signature rejected (len={len(data)}) — sending new token")
            token = os.urandom(20)
            conn.send_msg(A_AUTH, ADB_AUTH_TOKEN, 0, token)
            continue
        if a0 == ADB_AUTH_RSAPUBLICKEY:
            text = data.split(b"\0", 1)[0].decode(errors="replace")
            log(f"AUTH public key received: {text[:48]}...")
            if mode != "approve":
                log("AUTH public key rejected (known-only mode)")
                return False
            # Validate the mincrypt base64 blob (524 bytes) before accepting.
            import base64
            import binascii
            try:
                raw = base64.b64decode(text.split()[0], validate=True)
            except (IndexError, binascii.Error):
                log("AUTH malformed public key")
                return False
            if len(raw) != 524:
                log(f"AUTH public key bad length {len(raw)}")
                return False
            log("AUTH public key accepted (user approval simulated)")
            return True
        log(f"AUTH unknown subcommand {a0}")
        return False
    return False



def handle(sock, addr, root, features, log, auth_mode="none", auth_key=None):
    conn = Conn(sock, log)
    try:
        cmd, a0, a1, data = conn.read_msg()
        if cmd != A_CNXN:
            log(f"expected CNXN, got {cmd:08x}")
            return
        maxdata = a1 or 256 * 1024
        conn.skip_checksum = a0 >= 0x01000001
        log(f"CNXN from {addr} maxdata={maxdata}: {data[:96]!r}")
        if auth_mode != "none":
            if not perform_auth(conn, auth_mode, auth_key, log):
                log("AUTH failed; closing")
                return
        banner = (
            b"device::ro.product.name=fake;ro.product.model=stub;"
            b"ro.product.device=stub;features=" + ",".join(features).encode()
        )
        conn.send_msg(A_CNXN, A_VERSION, 1024 * 1024, banner)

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
                elif service == "track-app":
                    conn.send_msg(A_OKAY, dev_id, host_id)
                    serve_track_app(conn, dev_id, host_id, maxdata, log)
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
    parser.add_argument(
        "--auth-mode",
        choices=["none", "known", "approve"],
        default="none",
        help="simulate adbd AUTH handshake (known key or first-time approval)",
    )
    parser.add_argument("--auth-key", default=None, help="private/public PEM key for --auth-mode known")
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
            target=handle,
            args=(conn, addr, args.root, features, log, args.auth_mode, args.auth_key),
            daemon=True,
        ).start()


if __name__ == "__main__":
    main()
