#!/usr/bin/env python3
# 极端用例：官方 adb 与 wine 下的 adb-rs 在同一台真机 adbd 上逐项比对。
# 依赖：scripts/adb-tap.py 可选的抓帧；本脚本直接连 127.0.0.1:5555。
"""极端用例：同一台真实 adbd 上跑官方 adb 与 adb-rs，比较不变量（数量/字节/哈希/可用性）。"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time

SDK = "/workspace/android-sdk/platform-tools"
ADB = f"{SDK}/adb"
BIN = "/workspace/adb-rs/target/x86_64-pc-windows-gnu/release/adb-rs.exe"
SER = "127.0.0.1:5555"
DEV = "/data/local/tmp/ext"
SRC = "/tmp/ext-src"
ENV = dict(os.environ, WINEPREFIX="/workspace/.wine", WINEDEBUG="-all",
           ADB_RS_SERVER_LOG="/tmp/adbrs-server.log")
WIN = "Z:\\tmp\\ext-src"


def lp(which, rel, win_path=None):
    """官方 adb 是 Linux 程序，必须给 /tmp 路径；adb-rs 在 Wine 下用 Z:\ 路径。"""
    if which == "official":
        return f"{SRC}/{rel.replace(chr(92), '/')}"
    return win_path or f"{WIN}\\{rel}"


def sh(args, timeout=300):
    import tempfile
    fo = tempfile.TemporaryFile()
    fe = tempfile.TemporaryFile()
    try:
        try:
            p = subprocess.run(args, stdout=fo, stderr=fe, timeout=timeout, env=ENV)
            rc = p.returncode
        except subprocess.TimeoutExpired:
            rc = -9
        fo.seek(0); fe.seek(0)
        return rc, fo.read(), fe.read()
    finally:
        fo.close(); fe.close()


def clean_all():
    subprocess.run([ADB, "kill-server"], capture_output=True, env=ENV)
    for p in subprocess.run(["ps", "-eo", "pid,args"], capture_output=True).stdout.decode().splitlines():
        if "adb-rs.exe server" in p:
            subprocess.run(["kill", "-9", p.split()[0]], capture_output=True)
    subprocess.run(["pkill", "-9", "-x", "wineserver64"], capture_output=True)
    time.sleep(2)


def online(which, limit=120):
    for _ in range(limit):
        if which == "official":
            out = subprocess.run([ADB, "devices"], capture_output=True, env=ENV).stdout
        else:
            out = sh(["wine", BIN, "devices"], timeout=30)[1]
        for line in out.decode("utf-8", "replace").splitlines():
            if SER in line and "device" in line and "offline" not in line:
                return True
        time.sleep(1)
    return False


def start(which):
    clean_all()
    if which == "official":
        subprocess.run([ADB, "start-server"], capture_output=True, env=ENV)
        subprocess.run([ADB, "connect", SER], capture_output=True, env=ENV)
        base = [ADB, "-s", SER]
    else:
        sh(["wine", BIN, "connect", SER], timeout=120)
        base = ["wine", BIN, "-s", SER]
    if not online(which):
        raise SystemExit(f"{which}: device did not come online")
    return base


def dev_shell(base, cmd, timeout=180):
    return sh(base + ["shell", cmd], timeout=timeout)


def agg_device(base, path):
    """返回 (文件数, 总字节, 排序后内容的 md5)。"""
    cmd = (f"cd {path} 2>/dev/null && "
           f"find . -type f | wc -l; "
           f"find . -type f -exec cat {{}} + 2>/dev/null | wc -c; "
           f"find . -type f | sort | xargs cat 2>/dev/null | md5sum")
    rc, out, err = dev_shell(base, cmd)
    lines = out.decode("utf-8", "replace").split()
    if len(lines) < 3:
        return (None, None, None)
    return (int(lines[0]), int(lines[1]), lines[2])


def agg_local(path):
    if not os.path.isdir(path):
        return (None, None, None)
    files = []
    for root, _, names in os.walk(path):
        for n in names:
            files.append(os.path.join(root, n))
    files.sort()
    h = hashlib.md5()
    total = 0
    for f in files:
        data = open(f, "rb").read()
        total += len(data)
        h.update(data)
    return (len(files), total, h.hexdigest())


def prepare(which):
    base = start(which)
    dev_shell(base, f"rm -rf {DEV}; mkdir -p {DEV}")
    return base


def case_push_pull_many(base, which):
    dst = f"{DEV}/many-{which}"
    src = lp(which, "many")
    rc, _, err = sh(base + ["push", src, dst], timeout=600)
    dev = agg_device(base, dst)
    out = f"{which}/pull"
    shutil.rmtree(f"/tmp/ext-pull-many-{which}", ignore_errors=True)
    pull_local = (f"/tmp/ext-pull-many-{which}" if which == "official"
                  else f"Z:\\tmp\\ext-pull-many-{which}")
    rc2, _, err2 = sh(base + ["pull", dst, pull_local], timeout=600)
    loc = agg_local(f"/tmp/ext-pull-many-{which}")
    return dict(push_rc=rc, pull_rc=rc2, dev_count=dev[0], dev_bytes=dev[1],
                loc_count=loc[0], loc_bytes=loc[1], same_hash=dev[2] == loc[2])


def case_deep(base, which):
    depth = "/".join(["d"] * 20)
    dst = f"{DEV}/deep-{which}/{depth}/leaf.txt"
    rc, _, err = sh(base + ["push", lp(which, "deep\\leaf.txt"), dst], timeout=180)
    rc2, out, _ = dev_shell(base, f"test -f {dst} && echo yes")
    shutil.rmtree(f"/tmp/ext-deep-{which}", ignore_errors=True)
    pull_local = (f"/tmp/ext-deep-{which}" if which == "official"
                  else f"Z:\\tmp\\ext-deep-{which}")
    rc3, _, _ = sh(base + ["pull", f"{DEV}/deep-{which}", pull_local], timeout=180)
    loc = f"/tmp/ext-deep-{which}/{depth}/leaf.txt"
    return dict(push_rc=rc, exists=b"yes" in out, pull_rc=rc3,
                pulled=os.path.isfile(loc))


def case_binary(base, which):
    dst = f"{DEV}/bin-{which}.bin"
    rc, _, _ = sh(base + ["push", lp(which, "binary\\random5m.bin"), dst], timeout=600)
    shutil.rmtree(f"/tmp/ext-bin-{which}", ignore_errors=True)
    pull_local = (f"/tmp/ext-bin-{which}.bin" if which == "official"
                  else f"Z:\\tmp\\ext-bin-{which}.bin")
    rc2, _, _ = sh(base + ["pull", dst, pull_local], timeout=600)
    src = hashlib.md5(open(f"{SRC}/binary/random5m.bin", "rb").read()).hexdigest()
    dsth = None
    p = f"/tmp/ext-bin-{which}.bin"
    if os.path.isfile(p):
        dsth = hashlib.md5(open(p, "rb").read()).hexdigest()
    return dict(push_rc=rc, pull_rc=rc2, md5_match=src == dsth)


def case_tiny(base, which):
    ok = []
    for name, size in (("empty.bin", 0), ("one.bin", 1)):
        dst = f"{DEV}/tiny-{which}-{name}"
        rc, _, _ = sh(base + ["push", lp(which, f"tiny\\{name}"), dst], timeout=120)
        rc2, out, _ = dev_shell(base, f"stat -c %s {dst} 2>/dev/null || echo ?")
        got = out.decode().strip()
        ok.append(rc == 0 and rc2 == 0 and got == str(size))
    return dict(tiny_ok=all(ok))


def case_longname(base, which):
    name = "n" * 200 + ".txt"
    dst = f"{DEV}/{name}-{which}"
    rc, _, err = sh(base + ["push", lp(which, f"longname\\{name}"), dst], timeout=120)
    rc2, out, _ = dev_shell(base, f"test -f '{dst}' && echo yes")
    return dict(push_rc=rc, exists=b"yes" in out)


def case_weird_names(base, which):
    results = {}
    for name in ["sp ace.txt", "apo'strophe.txt", "中文 名字.txt", "-leading-dash.txt", "$dollar.txt"]:
        dst = f"{DEV}/w-{which}-{name}"
        rc, _, _ = sh(base + ["push", lp(which, f"weird\\{name}"), dst], timeout=120)
        # 名字里可能有单引号，不能用 `test -f '...'`；改为列目录后比对
        rc2, out, _ = dev_shell(base, f"ls {DEV}")
        results[name] = (rc == 0 and name.encode() in out)
    return dict(names_ok=results, all_ok=all(results.values()))


def case_concurrent(base, which):
    outs = {}
    lock = threading.Lock()

    def one(i):
        rc, out, err = sh(base + ["shell", f"echo start-{i}; sleep 0.3; echo end-{i}"], timeout=120)
        with lock:
            outs[i] = (rc, out.decode("utf-8", "replace").replace("\r", ""))

    ts = [threading.Thread(target=one, args=(i,)) for i in range(8)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    ok = sum(1 for i, (rc, o) in outs.items() if rc == 0 and f"start-{i}" in o and f"end-{i}" in o)
    return dict(concurrent_ok=ok, total=8)


def case_big_shell(base, which):
    rc, out, _ = sh(base + ["shell", "head -c 3000000 /dev/zero | md5sum"], timeout=300)
    want = hashlib.md5(b"\0" * 3000000).hexdigest()
    return dict(rc=rc, hash_ok=want in out.decode())


def case_interrupt(base, which):
    """启动 32MB push，1 秒后杀掉客户端，检查 server 仍可用。"""
    proc = subprocess.Popen(base + ["push", lp(which, "binary\\random5m.bin"), f"{DEV}/intr-{which}.bin"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=ENV)
    time.sleep(1.0)
    proc.kill()
    proc.wait(timeout=10)
    time.sleep(1)
    rc, out, _ = sh(base + ["shell", "echo alive-after-kill"], timeout=60)
    return dict(rc=rc, alive=b"alive-after-kill" in out)


def case_kill_server(which):
    """杀掉 server（仅 adb-rs）再重连，验证能自愈。"""
    for p in subprocess.run(["ps", "-eo", "pid,args"], capture_output=True).stdout.decode().splitlines():
        if "adb-rs.exe server" in p:
            subprocess.run(["kill", "-9", p.split()[0]], capture_output=True)
    subprocess.run(["pkill", "-9", "-x", "wineserver64"], capture_output=True)
    time.sleep(2)
    rc, out, _ = sh(["wine", BIN, "devices"], timeout=120)   # 自启新 server（无设备）
    rc2, out2, _ = sh(["wine", BIN, "connect", SER], timeout=120)
    rc3, out3, _ = sh(["wine", BIN, "-s", SER, "shell", "echo recovered"], timeout=120)
    return dict(server_restarted=rc == 0, connect_ok=rc2 == 0,
                shell_ok=b"recovered" in out3)


def case_slashes(base, which):
    """重复斜杠与尾斜杠。"""
    dst = f"{DEV}//slash-{which}//x.txt"
    rc, _, _ = sh(base + ["push", lp(which, "deep\\leaf.txt"), dst], timeout=120)
    rc2, out, _ = dev_shell(base, f"test -f {DEV}/slash-{which}/x.txt && echo yes")
    return dict(push_rc=rc, ok=b"yes" in out)


CASES = [
    ("many-files", case_push_pull_many),
    ("deep-20", case_deep),
    ("binary-5m", case_binary),
    ("tiny", case_tiny),
    ("longname-200", case_longname),
    ("weird-names", case_weird_names),
    ("concurrent-8", case_concurrent),
    ("shell-3m", case_big_shell),
    ("interrupt-push", case_interrupt),
    ("slashes", case_slashes),
]


def main():
    results = {}
    for which in ("official", "adb-rs"):
        print(f"===== {which} =====", flush=True)
        base = prepare(which)
        results[which] = {}
        for name, fn in CASES:
            t0 = time.time()
            try:
                r = fn(base, which)
            except Exception as e:  # noqa: BLE001
                r = {"error": str(e)}
            r["secs"] = round(time.time() - t0, 2)
            results[which][name] = r
            print(f"  {name:16s} {json.dumps(r, ensure_ascii=False)}", flush=True)
    # kill-server 只对 adb-rs
    print("===== adb-rs recovery =====", flush=True)
    results["adb-rs"]["kill-server"] = case_kill_server("adb-rs")
    print("  kill-server     ", json.dumps(results["adb-rs"]["kill-server"], ensure_ascii=False))

    print("\n===== 对照 =====")
    bad = 0
    for name, _ in CASES:
        a, b = results["official"][name], results["adb-rs"][name]
        keys = [k for k in a if k not in ("secs",)]
        diff = [k for k in keys if a.get(k) != b.get(k)]
        # 允许并发测试的绝对耗时差异
        status = "PASS" if not diff else "DIFF"
        if diff:
            bad += 1
        print(f"{status}  {name:16s} " + ("" if not diff else str({k: (a.get(k), b.get(k)) for k in diff})))
    print(f"\n{len(CASES) - bad}/{len(CASES)} 项一致")
    json.dump(results, open("/tmp/extreme-result.json", "w"), ensure_ascii=False, indent=1)
    return 0 if bad == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
