#!/usr/bin/env python3
"""Run the Wine virtual-USB test matrix for adb-rs (and official adb control).

Requirements (Linux host):
  * wine, x86_64-w64-mingw32-gcc, i686-w64-mingw32-gcc
  * a dedicated Wine prefix (--wine-prefix); the fake winusb/setupapi/cfgmgr32
    DLLs are installed into its system32/syswow64 (required for 32-bit
    official adb; 64-bit adb-rs uses WINEDLLOVERRIDES + the staging dir)
  * built adb-rs.exe (debug or release target) and optionally the official
    Windows platform-tools directory (adb.exe + AdbWin*.dll) for control runs

Scenarios:
  normal : VID 2e17/PID a001, bulk 81/01, mps 512
  weird  : VID 0bad/PID c0de, interrupt 83 + bulk IN 82 / OUT 05, mps 64
  serial : CDC-ACM class 02/02/01, bulk 81/02, mps 64 (must be ignored)
  tcp    : Linux fake-adbd over TCP via `adb connect` (transport control)
"""
import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent


def run(cmd, env=None, timeout=40, check=False):
    p = subprocess.run(
        cmd,
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )
    if check and p.returncode != 0:
        raise RuntimeError(f"command failed ({p.returncode}): {' '.join(map(str, cmd))}\n{p.stdout}\n{p.stderr}")
    return p


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def wait_port(port, timeout=8.0):
    end = time.time() + timeout
    while time.time() < end:
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return True
        except OSError:
            time.sleep(0.1)
    return False


def win_path(path):
    """Absolute host path as a Wine Z: drive Windows path (for Windows exes)."""
    return "Z:" + str(Path(path).resolve()).replace("/", "\\")


def md5(path):
    h = hashlib.md5()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


class Matrix:
    def __init__(self, args):
        self.args = args
        self.stage = Path(args.stage).resolve()
        self.wine_prefix = Path(args.wine_prefix).resolve()
        self.official_dir = Path(args.official_dir).resolve() if args.official_dir else None
        self.results = []
        self.tmp = Path(tempfile.mkdtemp(prefix="adb-vusb-"))

    # ---- build / install fake drivers -------------------------------------
    def build_dlls(self):
        dll_dir = self.stage / "dll"
        dll_dir.mkdir(parents=True, exist_ok=True)
        (dll_dir / "x86").mkdir(exist_ok=True)
        for arch, cc, extra, out in [
            ("x64", "x86_64-w64-mingw32-gcc", [], dll_dir),
            ("x86", "i686-w64-mingw32-gcc", ["-Wl,--kill-at"], dll_dir / "x86"),
        ]:
            for name, src, extra_libs in [
                ("winusb.dll", "fake_winusb.c", ["-lws2_32"]),
                ("setupapi.dll", "fake_setupapi.c", []),
                ("cfgmgr32.dll", "fake_cfgmgr32.c", []),
            ]:
                run(
                    [cc, "-O2", "-shared", *extra, "-o", str(out / name), str(HERE / src), *extra_libs],
                    check=True,
                )
        if not self.args.skip_install_dlls:
            sys32 = self.wine_prefix / "drive_c/windows/system32"
            syswow = self.wine_prefix / "drive_c/windows/syswow64"
            for d in (dll_dir,):
                for f in d.glob("*.dll"):
                    shutil.copy2(f, sys32 / f.name)
                    shutil.copy2(f, self.stage / f.name)
            for f in (dll_dir / "x86").glob("*.dll"):
                if syswow.is_dir():
                    shutil.copy2(f, syswow / f.name)
        # create fake device interface files that CreateFileW() can open
        fake_dir = self.wine_prefix / "drive_c/fakeusb"
        fake_dir.mkdir(parents=True, exist_ok=True)
        for name in [
            "usb#vid_2e17&pid_a001#FakeADB001",
            "usb#vid_0bad&pid_c0de#NoNameSer1",
        ]:
            (fake_dir / name).touch(exist_ok=True)

    def stage_binaries(self):
        rs_exe = Path(self.args.adb_rs_exe).resolve() if self.args.adb_rs_exe else None
        if rs_exe is None:
            for rel in [
                "target/x86_64-pc-windows-gnu/debug/adb-rs.exe",
                "target/x86_64-pc-windows-gnu/release/adb-rs.exe",
            ]:
                cand = REPO / rel
                if cand.exists():
                    rs_exe = cand
                    break
        if rs_exe is None or not rs_exe.exists():
            raise SystemExit("adb-rs.exe not found; pass --adb-rs-exe")
        shutil.copy2(rs_exe, self.stage / "adb-rs.exe")
        if self.official_dir:
            off_stage = self.stage / "official"
            off_stage.mkdir(exist_ok=True)
            for f in self.official_dir.iterdir():
                if f.suffix.lower() in (".exe", ".dll"):
                    shutil.copy2(f, off_stage / f.name)
            for f in (self.stage / "dll").glob("*.dll"):
                shutil.copy2(f, off_stage / f.name)

    # ---- env / process helpers --------------------------------------------
    def wine_env(self, usb_port=None, serial=None, usb_path=None, server_port=None):
        env = os.environ.copy()
        env.update(
            {
                "WINEPREFIX": str(self.wine_prefix),
                "WINEDEBUG": "-all",
                "WINEDLLOVERRIDES": "winusb=n,b;setupapi=n,b;cfgmgr32=n,b",
            }
        )
        if usb_port:
            env["ADB_FAKE_USB_PORT"] = str(usb_port)
        if serial:
            env["ADB_FAKE_USB_SERIAL"] = serial
        if usb_path:
            env["ADB_FAKE_USB_PATH"] = usb_path
        if server_port:
            env["ANDROID_ADB_SERVER_PORT"] = str(server_port)
        return env

    def kill_wine(self):
        subprocess.run(
            ["wineserver", "-k"],
            env={"WINEPREFIX": str(self.wine_prefix), "PATH": os.environ.get("PATH", "")},
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        time.sleep(0.3)

    def ensure_android_key(self):
        """Make sure the prefix has an RSA key both adb-rs and official adb reuse."""
        path = self.wine_prefix / "drive_c/users/user/.android/adbkey"
        if path.exists():
            return path
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric import rsa

        path.parent.mkdir(parents=True, exist_ok=True)
        key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        pem = key.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
        path.write_bytes(pem)
        os.chmod(path, 0o600)
        return path

    def start_sim(self, profile, name, features=None, auth_mode="none", auth_key=None):
        root = self.tmp / f"root-{name}"
        root.mkdir(parents=True, exist_ok=True)
        log = self.tmp / f"vusb-{name}.jsonl"
        port = free_port()
        cmd = [
            sys.executable,
            str(HERE / "vusb_device.py"),
            "--port",
            str(port),
            "--root",
            str(root),
            "--profile",
            profile,
            "--log-file",
            str(log),
        ]
        if features:
            cmd += ["--features", features]
        if auth_mode != "none":
            cmd += ["--auth-mode", auth_mode]
        if auth_key:
            cmd += ["--auth-key", auth_key]
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        line = proc.stdout.readline()
        if "vusb listening" not in line:
            raise RuntimeError(f"simulator failed: {line}\n{proc.stderr.read()}")
        return {"proc": proc, "port": port, "root": root, "log": log}

    def start_server(self, client, sim_port, serial, usb_path, server_port):
        env = self.wine_env(sim_port, serial, usb_path, server_port)
        srv_log = self.tmp / f"srv-{client}-{server_port}.log"
        fh = open(srv_log, "w")
        if client == "adb-rs":
            cmd = ["wine", str(self.stage / "adb-rs.exe"), "server"]
        else:
            cmd = ["wine", str(self.stage / "official/adb.exe"), "server", "nodaemon"]
        proc = subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL, stdout=fh, stderr=subprocess.STDOUT)
        if not wait_port(server_port, 6.0):
            proc.kill()
            raise RuntimeError(f"{client} server did not listen on {server_port}; log:\n{Path(srv_log).read_text()}")
        return proc, env, srv_log

    def client_cmd(self, client, args, env, timeout=30):
        if client == "adb-rs":
            cmd = ["wine", str(self.stage / "adb-rs.exe")] + args
        else:
            cmd = ["wine", str(self.stage / "official/adb.exe")] + args
        return run(cmd, env=env, timeout=timeout)

    # ---- scenarios --------------------------------------------------------
    def test_transport(self, client, scenario):
        if scenario == "tcp":
            return self.test_tcp(client)

        profiles = {
            "normal": ("adb", "2e17", "a001", "FakeADB001", 512, 200000),
            "weird": ("weird", "0bad", "c0de", "NoNameSer1", 64, 5000),
            "mixed": ("mixed", "0bad", "c0de", "NoNameSer1", 64, 5000),
            "serial": ("serial", "2e17", "a001", "SerialDev1", 64, 0),
            "auth-known": ("adb", "2e17", "a001", "FakeADB001", 512, 5000),
            "auth-approve": ("adb", "2e17", "a001", "FakeADB001", 512, 5000),
        }
        profile, vid, pid, serial, mps, fsize = profiles[scenario]
        usb_path = rf"C:\fakeusb\usb#vid_{vid}&pid_{pid}#{serial}"
        auth_mode = "none"
        auth_key = None
        if scenario == "auth-known":
            auth_mode = "known"
            auth_key = str(self.ensure_android_key())
        elif scenario == "auth-approve":
            auth_mode = "approve"
        sim = self.start_sim(
            profile, f"{client}-{scenario}", auth_mode=auth_mode, auth_key=auth_key
        )
        self.kill_wine()
        srv_port = free_port()
        srv = None
        detail = {}
        try:
            srv, env, srv_log = self.start_server(client, sim["port"], serial, usb_path, srv_port)
            time.sleep(1.0 if client == "adb-rs" else 1.8)
            devs = self.client_cmd(client, ["devices", "-l"], env)
            listed = serial in devs.stdout
            detail["devices_rc"] = devs.returncode
            detail["listed"] = listed
            if scenario == "serial":
                if listed:
                    raise AssertionError(f"CDC serial device was listed:\n{devs.stdout}")
                detail["rejected_non_adb"] = True
            else:
                if not listed or "device" not in devs.stdout:
                    raise AssertionError(f"device not listed ({devs.returncode}):\n{devs.stdout}\n{devs.stderr}")
                sh = self.client_cmd(client, ["-s", serial, "shell", "echo vusb-ok"], env)
                if "vusb-ok" not in sh.stdout:
                    raise AssertionError(f"shell failed: {sh.returncode} {sh.stdout!r} {sh.stderr!r}")
                local = self.tmp / f"in-{client}-{scenario}.bin"
                local.write_bytes(bytes((i * 37 + 11) & 0xFF for i in range(fsize)))
                pushed = self.client_cmd(
                    client,
                    ["-s", serial, "push", win_path(local), "/data/local/tmp/vusb.bin"],
                    env,
                )
                remote = sim["root"] / "data/local/tmp/vusb.bin"
                if pushed.returncode != 0 or not remote.exists() or md5(local) != md5(remote):
                    raise AssertionError(
                        f"push failed rc={pushed.returncode} stderr={pushed.stderr!r} exists={remote.exists()}"
                    )
                out = self.tmp / f"out-{client}-{scenario}.bin"
                pulled = self.client_cmd(
                    client,
                    ["-s", serial, "pull", "/data/local/tmp/vusb.bin", win_path(out)],
                    env,
                )
                if pulled.returncode != 0 or not out.exists() or md5(local) != md5(out):
                    raise AssertionError(f"pull failed rc={pulled.returncode} stderr={pulled.stderr!r}")
                detail["push_bytes"] = fsize
                detail["md5"] = md5(local)
                detail["pulled_ok"] = True
        finally:
            if srv is not None:
                srv.terminate()
                try:
                    srv.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    srv.kill()
            self.kill_wine()
            time.sleep(0.5)
            sim["proc"].terminate()
            try:
                sim["proc"].wait(timeout=3)
            except subprocess.TimeoutExpired:
                sim["proc"].kill()
        # analyze simulator log
        entries = []
        if sim["log"].exists():
            for line in sim["log"].read_text().splitlines():
                try:
                    entries.append(json.loads(line))
                except json.JSONDecodeError:
                    pass
        summaries = [e for e in entries if e.get("event") == "summary"]
        data_opens = [e for e in entries if e.get("event") == "data_open"]
        detail["connections"] = len(summaries)
        adbd_log_path = Path(str(sim["root"]) + ".adbd.log")
        adbd_log = adbd_log_path.read_text(errors="replace") if adbd_log_path.exists() else ""
        if scenario == "auth-known":
            if "AUTH signature verified" not in adbd_log:
                raise AssertionError(f"device did not verify AUTH signature; log:\n{adbd_log}")
            detail["auth"] = "signature-verified"
        elif scenario == "auth-approve":
            if "AUTH signature rejected" not in adbd_log or "AUTH public key accepted" not in adbd_log:
                raise AssertionError(f"approval flow not exercised; log:\n{adbd_log}")
            detail["auth"] = "public-key-approved"
        if scenario == "serial":
            if data_opens:
                raise AssertionError(f"serial profile opened bulk data: {data_opens}")
        else:
            if not summaries:
                raise AssertionError(f"no completed USB connection in simulator log: {entries[-5:]}")
            total_frames = sum(s.get("out_frames", 0) for s in summaries)
            max_out = max(s.get("out_max", 0) for s in summaries)
            oversize = sum(s.get("out_oversize", 0) for s in summaries)
            detail.update(
                out_frames=total_frames,
                out_max=max_out,
                expected_mps=mps,
                oversize=oversize,
                zlp=sum(s.get("out_zlp", 0) for s in summaries),
            )
            if max_out > mps or oversize:
                raise AssertionError(f"packet exceeded USB mps={mps}: max={max_out} oversize={oversize}")
        return detail

    def test_tcp(self, client):
        # Linux fake-adbd directly over TCP; also proves Wine's socket path.
        root = self.tmp / f"root-tcp-{client}"
        root.mkdir(parents=True, exist_ok=True)
        adbd = subprocess.Popen(
            [sys.executable, str(REPO / "scripts/fake-adbd.py"), "--port", "0", "--root", str(root)],
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        line = adbd.stdout.readline()
        port = int(line.split("127.0.0.1:")[1].split()[0])
        self.kill_wine()
        srv_port = free_port()
        srv = None
        sim_log = self.tmp / f"vusb-dummy-{client}.jsonl"
        sim = {"proc": adbd, "log": sim_log, "root": root}
        detail = {}
        try:
            # Start client server without a fake USB device by pointing at a
            # closed port; USB enumeration simply finds nothing.
            dead = free_port()
            srv, env, _ = self.start_server(client, dead, "NoUSB", None, srv_port)
            time.sleep(1.0 if client == "adb-rs" else 1.8)
            target = f"127.0.0.1:{port}"
            conn = self.client_cmd(client, ["connect", target], env)
            if conn.returncode != 0 or "connected" not in conn.stdout.lower():
                raise AssertionError(f"connect failed: {conn.stdout!r} {conn.stderr!r}")
            serial = target
            # Wait for device state
            listed = ""
            for _ in range(30):
                d = self.client_cmd(client, ["devices"], env)
                if target in d.stdout and "device" in d.stdout:
                    listed = d.stdout
                    break
                time.sleep(0.2)
            if not listed:
                raise AssertionError(f"tcp device not online: {d.stdout!r}")
            sh = self.client_cmd(client, ["-s", serial, "shell", "echo tcp-ok"], env)
            if "tcp-ok" not in sh.stdout:
                raise AssertionError(f"tcp shell failed: {sh.stdout!r} {sh.stderr!r}")
            local = self.tmp / f"tcp-{client}.bin"
            local.write_bytes(bytes((i * 13 + 3) & 0xFF for i in range(100000)))
            pushed = self.client_cmd(client, ["-s", serial, "push", win_path(local), "/data/local/tmp/tcp.bin"], env)
            remote = root / "data/local/tmp/tcp.bin"
            if pushed.returncode != 0 or not remote.exists() or md5(local) != md5(remote):
                raise AssertionError(f"tcp push failed: {pushed.returncode} {pushed.stderr!r}")
            out = self.tmp / f"tcp-out-{client}.bin"
            pulled = self.client_cmd(client, ["-s", serial, "pull", "/data/local/tmp/tcp.bin", win_path(out)], env)
            if pulled.returncode != 0 or md5(local) != md5(out):
                raise AssertionError(f"tcp pull failed: {pulled.returncode} {pulled.stderr!r}")
            detail.update(tcp_port=port, push_bytes=100000, pulled_ok=True)
        finally:
            if srv is not None:
                srv.terminate()
                try:
                    srv.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    srv.kill()
            self.kill_wine()
            sim["proc"].terminate()
            try:
                sim["proc"].wait(timeout=3)
            except subprocess.TimeoutExpired:
                sim["proc"].kill()
        return detail

    def run(self):
        self.build_dlls()
        self.stage_binaries()
        clients = ["adb-rs"]
        if self.official_dir:
            clients.append("official")
        scenarios = (
            self.args.scenarios.split(",")
            if self.args.scenarios
            else ["normal", "weird", "mixed", "serial", "auth-known", "auth-approve", "tcp"]
        )
        failures = 0
        for scenario in scenarios:
            for client in clients:
                name = f"{client}/{scenario}"
                try:
                    detail = self.test_transport(client, scenario)
                    self.results.append({"case": name, "status": "PASS", **detail})
                    print(f"PASS  {name}  {detail}", flush=True)
                except Exception as exc:  # noqa: BLE001
                    failures += 1
                    self.results.append({"case": name, "status": "FAIL", "error": str(exc)})
                    print(f"FAIL  {name}: {exc}", flush=True)
        report = {
            "tmp": str(self.tmp),
            "results": self.results,
            "passed": len(self.results) - failures,
            "failed": failures,
        }
        if self.args.report:
            Path(self.args.report).write_text(json.dumps(report, indent=2))
        print(f"\n{report['passed']} passed, {failures} failed; artifacts: {self.tmp}")
        return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--wine-prefix", required=True)
    parser.add_argument("--adb-rs-exe", default=None)
    parser.add_argument("--official-dir", default=None, help="dir with official Windows adb.exe + AdbWin*.dll")
    parser.add_argument("--stage", default="/tmp/adb-vusb-stage")
    parser.add_argument("--report", default=None)
    parser.add_argument("--scenarios", default=None, help="comma list: normal,weird,serial,tcp")
    parser.add_argument("--skip-install-dlls", action="store_true")
    args = parser.parse_args()
    sys.exit(Matrix(args).run())


if __name__ == "__main__":
    main()
