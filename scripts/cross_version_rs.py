#!/usr/bin/env python3
"""补跑 adb-rs 侧：每个版本单独启动模拟器，只跑 adb-rs，避免 server 切换污染。"""
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

RS = "/tmp/rs"
EMU = "/workspace/android-sdk/emulator/emulator"
ADB = "/workspace/android-sdk/platform-tools/adb"
ROOT = Path("/tmp/crossversion-rs")
AVDS = sys.argv[1:] or ["api21", "api27", "adbtest", "api36"]


def log(m):
    print(f"[{time.strftime('%H:%M:%S')}] {m}", flush=True)


def run(cmd, timeout=120):
    e = os.environ.copy()
    e["RS_TIMEOUT"] = str(timeout + 30)
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           timeout=timeout, env=e)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as ex:
        return 124, (ex.stdout or b"").decode("utf-8", "replace") + "\n<TIMEOUT>"


def hard_clean():
    # 彻底清 5037：官方 adb + adb-rs + wineserver
    run([ADB, "kill-server"], timeout=20)
    for p in os.popen("ps -eo pid,args 2>/dev/null | awk '/adb-rs.*server/ && !/awk/ {print $1}'").read().split():
        os.system(f"kill -9 {p} 2>/dev/null")
    os.system("pkill -9 -x wineserver64 2>/dev/null")
    time.sleep(2)


def wait_boot(timeout_s=360):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        rc, out = run([ADB, "devices"], timeout=30)
        if "emulator-5554" in out and "device" in out and "offline" not in out:
            rc, out = run([ADB, "shell", "getprop sys.boot_completed"], timeout=30)
            if out.strip() == "1":
                return True
        time.sleep(3)
    return False


def suite(base):
    base.mkdir(parents=True, exist_ok=True)
    S = "127.0.0.1:5555"

    def rs(*a, timeout=120):
        return run([RS, "-s", S] + list(a), timeout=timeout)

    r = {}
    rc, out = rs("shell", "getprop ro.build.version.release")
    r["release"] = out.strip()
    rc, out = rs("shell", "echo CROSS-OK")
    r["shell"] = {"ok": rc == 0 and "CROSS-OK" in out, "rc": rc, "out": out.strip()[:80]}

    src = base / "small.bin"
    src.write_bytes(os.urandom(256 << 10))
    rc1, o1 = rs("push", str(src), "/data/local/tmp/cross.bin", timeout=180)
    dst = base / "small.pulled"
    rc2, o2 = rs("pull", "/data/local/tmp/cross.bin", str(dst), timeout=180)
    h = lambda p: hashlib.md5(p.read_bytes()).hexdigest() if p.exists() else None
    r["file_256k"] = {"ok": rc1 == 0 and rc2 == 0 and h(src) == h(dst), "rc": [rc1, rc2],
                      "out1": o1.strip()[:80], "out2": o2.strip()[:80]}

    big = base / "big.bin"
    big.write_bytes(os.urandom(2 << 20))
    rc1, o1 = rs("push", str(big), "/data/local/tmp/cross-big.bin", timeout=180)
    bigdst = base / "big.pulled"
    rc2, o2 = rs("pull", "/data/local/tmp/cross-big.bin", str(bigdst), timeout=180)
    r["file_2m"] = {"ok": rc1 == 0 and rc2 == 0 and h(big) == h(bigdst), "rc": [rc1, rc2]}

    rc, out = rs("exec-out", "dd if=/dev/zero bs=1K count=4 2>/dev/null | md5sum", timeout=60)
    r["execout"] = {"rc": rc, "out": out.strip()[:80]}
    return r


def main():
    ROOT.mkdir(exist_ok=True)
    out = {}
    for avd in AVDS:
        log(f"===== rs 侧 {avd} =====")
        hard_clean()
        env = os.environ.copy()
        env.update(ANDROID_I_WANT_MY_TCG="yes", ANDROID_SDK_ROOT="/workspace/android-sdk",
                   ANDROID_HOME="/workspace/android-sdk")
        emu = subprocess.Popen([EMU, "-avd", avd, "-no-window", "-no-audio", "-no-boot-anim",
                                "-no-snapshot", "-accel", "off", "-gpu", "swiftshader_indirect",
                                "-no-metrics"], stdout=subprocess.DEVNULL,
                               stderr=subprocess.STDOUT, env=env)
        try:
            if not wait_boot():
                out[avd] = {"error": "boot failed"}
                log(f"{avd}: boot failed")
                continue
            log(f"{avd}: booted")
            hard_clean()  # 杀掉官方 server，让 adb-rs 独占 5037
            rc, o = run([RS, "connect", "127.0.0.1:5555"], timeout=60)
            log(f"  connect: {o.strip()[:100]}")
            time.sleep(2)
            rc, o = run([RS, "devices"], timeout=30)
            log(f"  devices: {o.strip()[:100]}")
            if "127.0.0.1:5555" not in o or "device" not in o:
                out[avd] = {"error": "rs connect failed", "devices": o.strip()[:200]}
                continue
            out[avd] = suite(ROOT / avd)
        finally:
            emu.terminate()
            try:
                emu.wait(timeout=20)
            except subprocess.TimeoutExpired:
                emu.kill()
            time.sleep(3)
        (ROOT / "results.json").write_text(json.dumps(out, ensure_ascii=False, indent=2))
    print(json.dumps(out, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
