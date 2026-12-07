#!/usr/bin/env python3
"""跨 Android 版本差分：逐版本启动模拟器，官方 adb 与 adb-rs 各跑核心协议用例。

已修复：
- AVD config.ini 的 image.sysdir.1 路径（avdmanager 在 SDK_ROOT=/workspace/android-sdk 下
  会错误写成 android-sdk/system-images/...，需去掉前缀）。
- 每个 runner 前彻底清理 5037，并在 rs 侧显式 connect 127.0.0.1:5555。
"""
import hashlib
import json
import os
import re
import subprocess
import time
from pathlib import Path

ADB = "/workspace/android-sdk/platform-tools/adb"
RS = "/tmp/rs"
CLEAN = "/tmp/clean.sh"
EMU = "/workspace/android-sdk/emulator/emulator"
AVDS = ["api21", "api27", "adbtest", "api36"]
ROOT = Path("/tmp/crossversion2")
NO_SERIAL = {"devices", "connect", "disconnect", "kill-server", "start-server", "help"}


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def run(cmd, timeout=120):
    e = os.environ.copy()
    e["RS_TIMEOUT"] = str(timeout + 30)
    try:
        p = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           timeout=timeout, env=e)
        return p.returncode, p.stdout.decode("utf-8", "replace")
    except subprocess.TimeoutExpired as ex:
        return 124, (ex.stdout or b"").decode("utf-8", "replace") + "\n<TIMEOUT>"


def clean():
    subprocess.run([CLEAN], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)


def wait_boot(serial_kind):
    # 官方 adb 枚举
    for _ in range(120):
        rc, out = run([ADB, "devices"], timeout=30)
        if "emulator-5554" in out and "device" in out and "offline" not in out:
            rc, out = run([ADB, "shell", "getprop sys.boot_completed"], timeout=30)
            if out.strip() == "1":
                return True
        time.sleep(2)
    return False


def ensure_health(runner, serial):
    clean()
    cmd = [ADB] if runner == "official" else [RS]
    if runner == "rs":
        run(cmd + ["connect", "127.0.0.1:5555"], timeout=60)
    for _ in range(20):
        rc, out = run(cmd + ["devices"], timeout=30)
        if re.search(rf"{re.escape(serial)}\s+device\b", out):
            return True
        time.sleep(1.5)
    log(f"  WARNING {runner} 设备异常: {out.strip()[:120]}")
    return False


def suite(runner, serial, base):
    cmd = [ADB] if runner == "official" else [RS]
    base.mkdir(parents=True, exist_ok=True)

    def adb(*args, timeout=120):
        a = list(args)
        if a and a[0] not in NO_SERIAL:
            a = ["-s", serial] + a
        return run(cmd + a, timeout=timeout)

    r = {}
    rc, out = adb("shell", "getprop ro.build.version.release")
    r["release"] = out.strip()
    rc, out = adb("shell", "getprop ro.build.version.sdk")
    r["sdk"] = out.strip()
    rc, out = adb("features")
    r["features"] = out.strip()[:200]

    rc, out = adb("shell", "echo CROSS-OK")
    r["shell"] = {"ok": rc == 0 and "CROSS-OK" in out, "rc": rc, "out": out.strip()[:80]}

    src = base / "small.bin"
    src.write_bytes(os.urandom(256 << 10))
    rc1, o1 = adb("push", str(src), "/data/local/tmp/cross.bin", timeout=180)
    dst = base / "small.pulled"
    rc2, o2 = adb("pull", "/data/local/tmp/cross.bin", str(dst), timeout=180)
    h = lambda p: hashlib.md5(p.read_bytes()).hexdigest() if p.exists() else None
    r["file_256k"] = {"ok": rc1 == 0 and rc2 == 0 and h(src) == h(dst), "rc": [rc1, rc2]}

    big = base / "big.bin"
    big.write_bytes(os.urandom(2 << 20))
    rc1, o1 = adb("push", str(big), "/data/local/tmp/cross-big.bin", timeout=180)
    bigdst = base / "big.pulled"
    rc2, o2 = adb("pull", "/data/local/tmp/cross-big.bin", str(bigdst), timeout=180)
    r["file_2m"] = {"ok": rc1 == 0 and rc2 == 0 and h(big) == h(bigdst), "rc": [rc1, rc2]}

    rc, out = adb("exec-out", "dd if=/dev/zero bs=1K count=4 2>/dev/null | md5sum", timeout=60)
    r["execout"] = {"rc": rc, "out": out.strip()[:80]}
    return r


def main():
    ROOT.mkdir(exist_ok=True)
    out = {}
    for avd in AVDS:
        log(f"===== 启动 {avd} =====")
        clean()
        env = os.environ.copy()
        env.update(ANDROID_I_WANT_MY_TCG="yes", ANDROID_SDK_ROOT="/workspace/android-sdk",
                   ANDROID_HOME="/workspace/android-sdk")
        emu = subprocess.Popen([EMU, "-avd", avd, "-no-window", "-no-audio", "-no-boot-anim",
                                "-no-snapshot", "-accel", "off", "-gpu", "swiftshader_indirect",
                                "-no-metrics"], stdout=subprocess.DEVNULL,
                               stderr=subprocess.STDOUT, env=env)
        try:
            if not wait_boot("official"):
                log(f"{avd}: 启动失败")
                out[avd] = {"error": "boot failed"}
                continue
            log(f"{avd}: 启动完成")
            res = {}
            for runner, serial in (("official", "emulator-5554"), ("rs", "127.0.0.1:5555")):
                if not ensure_health(runner, serial):
                    res[runner] = {"error": "device not ready"}
                    continue
                res[runner] = suite(runner, serial, ROOT / avd / runner)
            out[avd] = res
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
