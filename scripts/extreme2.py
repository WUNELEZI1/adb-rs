#!/usr/bin/env python3
"""极端用例对照：官方 adb vs adb-rs（Wine），在同一 adbd 上双跑并比较。"""
import argparse
import concurrent.futures
import hashlib
import json
import os
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ADB = "/workspace/android-sdk/platform-tools/adb"
RS = "/tmp/rs"
CLEAN = "/tmp/clean.sh"
ROOT = Path("/tmp/extreme2")
REMOTE = "/data/local/tmp/e2"

RUNNERS = {
    "official": [ADB],
    "rs": [RS],
}
# 官方 adb 自动发现模拟器，串号 emulator-5554；
# adb-rs 不自动发现 TCP 设备，需显式 connect，串号 127.0.0.1:5555。
SERIAL_BY_RUNNER = {
    "official": "emulator-5554",
    "rs": "127.0.0.1:5555",
}
# 这些是 host 级命令，不能带 -s
NO_SERIAL = {"devices", "connect", "disconnect", "kill-server", "start-server", "help"}


def log(msg):
    print(f"[{time.strftime('%H:%M:%S')}] {msg}", flush=True)


def clean_server():
    subprocess.run([CLEAN], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)


def ensure_health(runner):
    """确保 5037 上没有别的 server，且设备真正在线。"""
    clean_server()
    cmd = RUNNERS[runner]
    serial = SERIAL_BY_RUNNER[runner]
    import re
    if runner == "rs":
        run(cmd + ["connect", "127.0.0.1:5555"], timeout=60)
    for i in range(20):
        rc, out = run(cmd + ["devices"], timeout=30)
        if re.search(rf"{re.escape(serial)}\s+device\b", out):
            return True
        if runner == "official" and i == 3:
            run(cmd + ["reconnect", "offline"], timeout=30)
        time.sleep(1.5)
    log(f"WARNING: {runner} 设备状态异常: {out.strip()[:200]}")
    return False


def run(cmd, timeout=300, check=False, env=None):
    e = os.environ.copy()
    e["RS_TIMEOUT"] = str(timeout + 30)
    if env:
        e.update(env)
    try:
        p = subprocess.run(
            cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            timeout=timeout, env=e,
        )
        out = p.stdout.decode("utf-8", "replace")
        if check and p.returncode != 0:
            raise RuntimeError(f"cmd failed ({p.returncode}): {' '.join(cmd[:4])} -> {out[:300]}")
        return p.returncode, out
    except subprocess.TimeoutExpired as ex:
        return 124, (ex.stdout or b"").decode("utf-8", "replace") + "\n<TIMEOUT>"


def md5(path):
    h = hashlib.md5()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def tree_md5(base):
    base = Path(base)
    entries = {}
    for p in sorted(base.rglob("*")):
        rel = str(p.relative_to(base))
        if p.is_file():
            entries[rel] = md5(p)
        elif p.is_dir():
            entries[rel + "/"] = ""
    h = hashlib.md5()
    for k, v in sorted(entries.items()):
        h.update(k.encode("utf-8", "surrogateescape") + b"\0" + v.encode() + b"\n")
    return len(entries), h.hexdigest()


def suite(name, runner, cases):
    ensure_health(runner)
    base = ROOT / name
    shutil.rmtree(base, ignore_errors=True)
    base.mkdir(parents=True)

    serial = SERIAL_BY_RUNNER[runner]

    def adb(*args, timeout=300, check=False):
        args = list(args)
        if args and args[0] not in NO_SERIAL:
            args = ["-s", serial] + args
        return run(RUNNERS[runner] + args, timeout=timeout, check=check)

    def shell(cmd, timeout=300):
        return adb("shell", cmd, timeout=timeout)

    def ensure_remote_dir():
        shell(f"rm -rf {REMOTE}; mkdir -p {REMOTE}")

    results = {}
    ensure_remote_dir()

    if "big" in cases:
        log(f"{name}: 128 MiB 大文件")
        src = base / "big.bin"
        with open(src, "wb") as f:
            for _ in range(128):
                f.write(os.urandom(1 << 20))
        src_md5 = md5(src)
        t0 = time.time()
        rc1, o1 = adb("push", str(src), REMOTE + "/big.bin", timeout=600)
        t_push = time.time() - t0
        t0 = time.time()
        rc2, o2 = adb("pull", REMOTE + "/big.bin", str(base / "big.pulled"), timeout=600)
        t_pull = time.time() - t0
        ok = rc1 == 0 and rc2 == 0 and (base / "big.pulled").exists() and md5(base / "big.pulled") == src_md5
        results["big"] = {
            "ok": ok, "returncodes": [rc1, rc2],
            "md5": src_md5, "pulled_md5": md5(base / "big.pulled") if (base / "big.pulled").exists() else None,
            "push_s": round(t_push, 2), "pull_s": round(t_pull, 2),
        }

    if "small" in cases:
        log(f"{name}: 5000 小文件")
        d = base / "many"
        for i in range(5000):
            sub = d / f"d{i % 25:02d}"
            sub.mkdir(parents=True, exist_ok=True)
            (sub / f"f{i:04d}.txt").write_text(f"EXTREME-{i}-" + ("x" * (i % 50)))
        t0 = time.time()
        rc1, o1 = adb("push", str(d), REMOTE + "/many", timeout=900)
        t_push = time.time() - t0
        t0 = time.time()
        rc2, o2 = adb("pull", REMOTE + "/many", str(base / "many_out"), timeout=900)
        t_pull = time.time() - t0
        n1, h1 = tree_md5(d)
        n2, h2 = tree_md5(base / "many_out") if (base / "many_out").exists() else (0, "")
        results["small"] = {
            "ok": rc1 == 0 and rc2 == 0 and n1 == n2 and h1 == h2,
            "returncodes": [rc1, rc2], "files": [n1, n2], "md5": [h1, h2],
            "push_s": round(t_push, 2), "pull_s": round(t_pull, 2),
        }

    if "weird" in cases:
        log(f"{name}: 特殊字符路径")
        d = base / "weird"
        d.mkdir()
        names = [
            "space name", "quote'name", 'double"quote', "dollar$name", "back\\slash",
            "中文名字", "😀emoji", "-leading-dash", "semi;colon", "pipe|name",
            "glob*name", "question?name", "tab\tname", "new\nline", "a" * 200,
        ]
        for i, nm in enumerate(names):
            (d / nm).write_bytes(f"WEIRD-{i}-".encode() + bytes([i]) * 37)
        rc1, o1 = adb("push", str(d), REMOTE + "/weird", timeout=300)
        rc2, o2 = adb("pull", REMOTE + "/weird", str(base / "weird_out"), timeout=300)
        n1, h1 = tree_md5(d)
        n2, h2 = tree_md5(base / "weird_out") if (base / "weird_out").exists() else (0, "")
        results["weird"] = {
            "ok": rc1 == 0 and rc2 == 0 and n1 == n2 and h1 == h2,
            "returncodes": [rc1, rc2], "files": [n1, n2], "md5": [h1, h2],
            "push_out": o1.strip()[:300], "pull_out": o2.strip()[:300],
            "names": names,
        }

    if "deep" in cases:
        log(f"{name}: 超深目录")
        remote = REMOTE + "/deep"
        parts = "/".join(f"lvl{i:02d}" for i in range(40))
        shell(f"rm -rf {remote}; mkdir -p {remote}/{parts}")
        rc, o1 = shell(f"echo deep-ok > {remote}/{parts}/leaf.txt")
        rc2, o2 = adb("pull", f"{remote}/{parts}/leaf.txt", str(base / "leaf.txt"), timeout=120)
        content = (base / "leaf.txt").read_text().strip() if (base / "leaf.txt").exists() else None
        results["deep"] = {"ok": rc == 0 and rc2 == 0 and content == "deep-ok",
                           "returncodes": [rc, rc2], "content": content,
                           "shell_out": o1.strip()[:200], "pull_out": o2.strip()[:200]}

    if "concurrent" in cases:
        log(f"{name}: 50 并发 shell + 20 并发 push")
        with concurrent.futures.ThreadPoolExecutor(max_workers=25) as ex:
            futs = {ex.submit(shell, f"echo CONC-{i}", timeout=60): i for i in range(50)}
            shell_ok = 0
            for f, i in futs.items():
                rc, out = f.result()
                if rc == 0 and out.strip() == f"CONC-{i}":
                    shell_ok += 1
        srcs = []
        for i in range(20):
            p = base / f"c{i}.bin"
            p.write_bytes(os.urandom(256 << 10))
            srcs.append(p)
        with concurrent.futures.ThreadPoolExecutor(max_workers=10) as ex:
            futs = [ex.submit(adb, "push", str(p), f"{REMOTE}/c{i}.bin", timeout=120) for i, p in enumerate(srcs)]
            push_ok = sum(1 for f in futs if f.result()[0] == 0)
        with concurrent.futures.ThreadPoolExecutor(max_workers=10) as ex:
            futs = {ex.submit(adb, "pull", f"{REMOTE}/c{i}.bin", str(base / f"c{i}.pulled"), timeout=120): i for i in range(20)}
            pull_ok = 0
            pull_fail = []
            for f, i in futs.items():
                rc, _ = f.result()
                p = base / f"c{i}.pulled"
                if rc == 0 and p.exists() and md5(p) == md5(srcs[i]):
                    pull_ok += 1
                else:
                    pull_fail.append(i)
        results["concurrent"] = {"ok": shell_ok == 50 and push_ok == 20 and pull_ok == 20,
                                 "shell": shell_ok, "push": push_ok, "pull": pull_ok,
                                 "pull_fail": pull_fail}

    if "fuzz" in cases:
        log(f"{name}: 协议/参数模糊输入")
        bad = [
            ("forward", "tcp:abc", "tcp:1"),
            ("forward", "tcp:99999", "tcp:1"),
            ("forward", "tcp:0", "tcp:0"),
            ("forward", "tcp:1", "localabstract:"),
            ("forward", "--no-rebind", "tcp:1", "tcp:1"),
            ("reverse", "tcp:abc", "tcp:1"),
            ("reverse", "tcp:1", "localabstract:"),
            ("install", "/dev/null"),
            ("push", "/does/not/exist", REMOTE),
            ("pull", "/does/not/exist", str(base)),
            ("emu", "illegal_cmd"),
            ("uninstall", "com.example.doesnotexist"),
        ]
        fuzz = []
        for args in bad:
            rc, out = adb(*args, timeout=15)
            fuzz.append({"args": list(args), "rc": rc, "out": out.strip()[:200]})
        # 超长 shell 参数
        rc_long, out_long = adb("shell", "echo " + "A" * 50000, timeout=30)
        fuzz.append({"args": ["shell", "echo <50000 A>"], "rc": rc_long, "out": out_long.strip()[:200]})
        results["fuzz"] = {"cases": fuzz}

    if "stream" in cases:
        log(f"{name}: 流式与长输出")
        rc1, o1 = shell("dd if=/dev/zero bs=1M count=10 2>/dev/null | md5sum", timeout=120)
        rc2, o2 = adb("exec-out", "dd if=/dev/zero bs=1M count=8 2>/dev/null | md5sum", timeout=120)
        # 长命令中途杀客户端
        p = subprocess.Popen(RUNNERS[runner] + ["shell", "sleep 60"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        time.sleep(2)
        p.terminate()
        try:
            p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            p.kill()
        rc3, o3 = shell("echo alive-after-kill", timeout=30)
        results["stream"] = {
            "ok": rc1 == 0 and rc2 == 0 and rc3 == 0 and o3.strip() == "alive-after-kill",
            "returncodes": [rc1, rc2, rc3],
            "shell_md5": o1.strip().split()[0] if o1.strip() else None,
            "execout_md5": o2.strip().split()[0] if o2.strip() else None,
        }

    if "symlink" in cases:
        log(f"{name}: 符号链接 / 只读目录 / 空目录")
        shell(f"rm -rf {REMOTE}/links; mkdir -p {REMOTE}/links/empty")
        rc_ln, _ = shell(f"ln -sf /data/local/tmp/e2/big.bin {REMOTE}/links/link.bin")
        rc_pull, o_pull = adb("pull", REMOTE + "/links", str(base / "links_out"), timeout=120)
        rc_sys, o_sys = adb("push", str(base / "big.bin") if (base / "big.bin").exists() else str(RS), "/system/denied.bin", timeout=60)
        (base / "emptydir").mkdir(exist_ok=True)
        rc_empty, o_empty = adb("push", str(base / "emptydir"), REMOTE + "/links/empty2", timeout=60)
        results["symlink"] = {
            "returncodes": [rc_ln, rc_pull, rc_sys, rc_empty],
            "pull_out": o_pull.strip()[:200], "readonly_out": o_sys.strip()[:200],
            "empty_out": o_empty.strip()[:200],
        }

    return results


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", nargs="+", default=["big", "small", "weird", "deep", "concurrent", "fuzz", "stream", "symlink"])
    ap.add_argument("--runners", nargs="+", default=["official", "rs"])
    args = ap.parse_args()
    ROOT.mkdir(exist_ok=True)
    out = {}
    for r in args.runners:
        log(f"===== 开始 {r} =====")
        out[r] = suite(r, r, args.cases)
        (ROOT / f"{r}.json").write_text(json.dumps(out[r], ensure_ascii=False, indent=2))
    (ROOT / "results.json").write_text(json.dumps(out, ensure_ascii=False, indent=2))
    print(json.dumps(out, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
