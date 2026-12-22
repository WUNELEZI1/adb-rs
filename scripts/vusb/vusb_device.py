#!/usr/bin/env python3
"""Virtual USB ADB device for the Wine / USB transport test harness.

The Windows `winusb.dll` shim (scripts/vusb/fake_winusb.c) connects here. Each
connection first receives a small text descriptor header:

    VUSB1 <class> <subclass> <protocol> <num_pipes>
    <type> <pipe_id> <max_packet_size> <interval>   (one per endpoint)

After that, bidirectional bulk packets are framed as `<u32le length><bytes>`.
The first frame lazily opens a connection to scripts/fake-adbd.py so the real
ADB protocol (CNXN/AUTH/OPEN/WRTE/...) runs unchanged over this simulated USB
link. Probe-only connections close before sending a frame.

Profiles cover a normal ADB function, an off-brand device with non-standard
endpoint numbers/small packets/extra interrupt endpoint, and a CDC-ACM serial
function that must NOT be mistaken for ADB.
"""
import argparse
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import threading
import time

PROFILES = {
    # class, subclass, protocol, [(type, id, mps, interval)]
    # type: 2 = bulk, 3 = interrupt (USBD_PIPE_TYPE values)
    "adb": (0xFF, 0x42, 0x01, [(2, 0x81, 512, 0), (2, 0x01, 512, 0)]),
    "weird": (
        0xFF,
        0x42,
        0x01,
        [(3, 0x83, 8, 10), (2, 0x82, 64, 0), (2, 0x05, 64, 0)],
    ),
    "serial": (0x02, 0x02, 0x01, [(2, 0x81, 64, 0), (2, 0x02, 64, 0)]),
    # Asymmetric endpoint packet sizes (bulk IN 512 / bulk OUT 64).
    "mixed": (0xFF, 0x42, 0x01, [(2, 0x81, 512, 0), (2, 0x02, 64, 0)]),
}


def recv_exact(sock, n):
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            return None
        buf += chunk
    return buf


class Sim:
    def __init__(self, args):
        self.args = args
        self.profile = PROFILES[args.profile]
        self.log_lock = threading.Lock()
        self.log_fh = open(args.log_file, "a", buffering=1) if args.log_file else None
        self.adbd_port = None
        self.adbd_child = None

    def log(self, event, **fields):
        row = {"t": time.strftime("%H:%M:%S"), "event": event}
        row.update(fields)
        line = json.dumps(row)
        with self.log_lock:
            if self.log_fh is not None:
                self.log_fh.write(line + "\n")
            if self.args.verbose:
                print(line, flush=True)

    def start_adbd(self):
        script = os.path.join(os.path.dirname(__file__), "..", "fake-adbd.py")
        cmd = [
            sys.executable,
            script,
            "--port",
            "0",
            "--root",
            self.args.root,
            "--log-file",
            self.args.root.rstrip("/") + ".adbd.log",
        ]
        if self.args.features:
            cmd += ["--features", self.args.features]
        if self.args.auth_mode != "none":
            cmd += ["--auth-mode", self.args.auth_mode]
        if self.args.auth_key:
            cmd += ["--auth-key", self.args.auth_key]
        child = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        line = child.stdout.readline()
        port = int(line.split("127.0.0.1:")[1].split()[0])
        self.adbd_child = child
        self.adbd_port = port
        self.log("adbd", port=port)
        return port

    def next_adbd_connection(self):
        s = socket.create_connection(("127.0.0.1", self.adbd_port))
        s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        return s

    def handle_client(self, conn, addr):
        cls, sub, proto, pipes = self.profile
        header = f"VUSB1 {cls} {sub} {proto} {len(pipes)}\n"
        for typ, pid, mps, itv in pipes:
            header += f"{typ} {pid} {mps} {itv}\n"
        try:
            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
            conn.sendall(header.encode())
        except OSError:
            conn.close()
            return
        self.log("config_sent", peer=addr[1], profile=self.args.profile)

        # Wait for the first framed packet. Enumeration probes just disconnect.
        head = recv_exact(conn, 4)
        if head is None:
            self.log("probe_closed", peer=addr[1])
            conn.close()
            return
        first_len = struct.unpack("<I", head)[0]
        payload = recv_exact(conn, first_len) if first_len else b""
        if payload is None:
            conn.close()
            return

        if self.adbd_port is None:
            self.start_adbd()
        adbd = self.next_adbd_connection()
        self.log("data_open", peer=addr[1], first_frame=first_len)
        if payload:
            adbd.sendall(payload)

        stats = {
            "out_frames": 1,
            "out_bytes": len(payload),
            "out_max": first_len,
            "out_zlp": 1 if first_len == 0 else 0,
            "out_oversize": 0,
            "in_frames": 0,
            "in_bytes": 0,
            "peer": addr[1],
        }
        mps_out = max([p[2] for p in pipes if p[1] & 0x80 == 0] or [64])
        if first_len > mps_out:
            stats["out_oversize"] += 1

        closed = threading.Event()

        def send_in_frame(data):
            conn.sendall(struct.pack("<I", len(data)) + data)
            stats["in_frames"] += 1
            stats["in_bytes"] += len(data)

        def pump_adbd_to_client():
            # Real adbd writes the 24-byte ADB header as one USB transfer and
            # the payload as one or more transfers; official adb reads header
            # and payload separately (a 24-byte ReadPipe buffer). Frame the
            # stream the same way so both clients see realistic transfers.
            pending = bytearray()
            payload_left = 0
            try:
                while True:
                    data = adbd.recv(self.args.in_chunk)
                    if not data:
                        if pending:
                            send_in_frame(bytes(pending))
                        break
                    pending.extend(data)
                    while pending:
                        if payload_left == 0:
                            if len(pending) < 24:
                                break
                            header = bytes(pending[:24])
                            del pending[:24]
                            send_in_frame(header)
                            payload_left = struct.unpack("<I", header[12:16])[0]
                            continue
                        if payload_left > len(pending):
                            break
                        frame = bytes(pending[:payload_left])
                        del pending[:payload_left]
                        payload_left = 0
                        send_in_frame(frame)
            except OSError as exc:
                self.log("adbd_pump_error", error=str(exc), peer=addr[1])
            finally:
                closed.set()
                try:
                    conn.shutdown(socket.SHUT_WR)
                except OSError:
                    pass

        t = threading.Thread(target=pump_adbd_to_client, daemon=True)
        t.start()

        try:
            while True:
                head = recv_exact(conn, 4)
                if head is None:
                    break
                n = struct.unpack("<I", head)[0]
                data = recv_exact(conn, n) if n else b""
                if data is None:
                    break
                stats["out_frames"] += 1
                stats["out_bytes"] += n
                stats["out_max"] = max(stats["out_max"], n)
                if n == 0:
                    stats["out_zlp"] += 1
                if n > mps_out:
                    stats["out_oversize"] += 1
                if data:
                    adbd.sendall(data)
        except OSError:
            pass
        finally:
            closed.set()
            try:
                adbd.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            adbd.close()
            conn.close()
            t.join(timeout=1)
            self.log("summary", **stats)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, default=0)
    parser.add_argument("--root", default="/tmp/vusb-root")
    parser.add_argument("--profile", choices=sorted(PROFILES), default="adb")
    parser.add_argument("--features", default=None)
    parser.add_argument("--auth-mode", default="none", choices=["none", "known", "approve"])
    parser.add_argument("--auth-key", default=None)
    parser.add_argument("--in-chunk", type=int, default=4096)
    parser.add_argument("--log-file", default=None)
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args()
    os.makedirs(args.root, exist_ok=True)
    sim = Sim(args)

    def _on_term(_signum, _frame):
        if sim.adbd_child is not None:
            try:
                sim.adbd_child.kill()
            except OSError:
                pass
        sys.exit(0)

    signal.signal(signal.SIGTERM, _on_term)
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", args.port))
    srv.listen(16)
    port = srv.getsockname()[1]
    print(f"vusb listening on 127.0.0.1:{port} profile={args.profile}", flush=True)
    try:
        while True:
            conn, addr = srv.accept()
            threading.Thread(target=sim.handle_client, args=(conn, addr), daemon=True).start()
    finally:
        if sim.adbd_child is not None:
            sim.adbd_child.kill()


if __name__ == "__main__":
    main()
