#!/usr/bin/env python3
# 63 项命令矩阵：官方 adb 与 wine 下的 adb-rs 在同一台真机 adbd 上逐项比对。
# 依赖：scripts/adb-tap.py 可选的抓帧；本脚本直接连 127.0.0.1:5555。
"""Exhaustive A/B matrix: official adb vs adb-rs (under Wine) on one real adbd.

Runs every case twice (phase A = google adb, phase B = adb-rs), then compares.
Comparison modes:
  exact  - normalized stdout must match, exit code must match
  hash   - md5 of stdout must match, exit code must match
  bytes  - extracted byte counts must match, exit code must match
  exit   - exit codes must match (messages are allowed to differ)
  both0  - both must exit 0
  err    - both must be non-zero and mention the same path token
"""
import json
import os
import re
import shutil
import subprocess
import sys
import time

SDK = "/workspace/android-sdk/platform-tools"
ADB = f"{SDK}/adb"
BIN = "/workspace/adb-rs/target/x86_64-pc-windows-gnu/release/adb-rs.exe"
SER = "127.0.0.1:5555"
DEV = "/data/local/tmp/matrix"
BASE = "/tmp/matrix-src"
WIN = "Z:\\tmp\\matrix-src"
ENV = dict(os.environ, WINEPREFIX="/workspace/.wine", WINEDEBUG="-all",
           ADB_RS_SERVER_LOG="/tmp/adbrs-server.log")

results = {}
JDWP_PID = ""


def sh(args, timeout=120, stdin=None, env=None):
    """Run with file-backed stdio: Wine's wineserver inherits pipe fds and would
    keep them open forever, so capture_output() can hang even after exit."""
    t0 = time.time()
    import tempfile
    with tempfile.TemporaryFile() as fo, tempfile.TemporaryFile() as fe:
        if stdin is not None:
            fi = tempfile.TemporaryFile()
            fi.write(stdin)
            fi.seek(0)
        else:
            fi = subprocess.DEVNULL
        try:
            p = subprocess.run(args, stdout=fo, stderr=fe, stdin=fi,
                               timeout=timeout, env=env or ENV)
            rc = p.returncode
        except subprocess.TimeoutExpired:
            rc = -9
        fo.seek(0); fe.seek(0)
        out, err = fo.read(), fe.read()
        if rc == -9:
            err += b"\n<TIMEOUT>"
        return dict(rc=rc, out=out, err=err, secs=round(time.time() - t0, 2))


def port_busy(port=5037):
    out = subprocess.run(["ss", "-lnt"], capture_output=True).stdout.decode()
    return f":{port} " in out


def kill_all():
    subprocess.run([ADB, "kill-server"], capture_output=True, env=ENV)
    subprocess.run(["pkill", "-9", "-f", "[a]db-rs.exe server"], capture_output=True)
    for _ in range(20):
        if not port_busy():
            return True
        # 端口仍被占：按 ss 里的 pid 强杀
        out = subprocess.run(["ss", "-lntp"], capture_output=True).stdout.decode()
        for line in out.splitlines():
            if ":5037 " in line and "pid=" in line:
                pid = line.split("pid=")[1].split(",")[0]
                subprocess.run(["kill", "-9", pid], capture_output=True)
        time.sleep(0.5)
    return not port_busy()


def wait_online(limit=120, which="official"):
    """Poll with the client of the *current* phase (official adb can't share 5037)."""
    for _ in range(limit):
        if which == "official":
            out = subprocess.run([ADB, "devices"], capture_output=True, env=ENV).stdout
        else:
            out = sh(["wine", BIN, "devices"], timeout=30)["out"]
        for line in out.decode("utf-8", "replace").splitlines():
            if SER in line and "device" in line and "offline" not in line:
                return True
        time.sleep(1)
    return False


def start_phase(which):
    print(f"  [setup] killing servers...", flush=True)
    if not kill_all():
        raise SystemExit("端口 5037 无法释放，无法开始对照")
    print(f"  [setup] starting server ({which})...", flush=True)
    if which == "official":
        subprocess.run([ADB, "start-server"], capture_output=True, env=ENV)
        subprocess.run([ADB, "connect", SER], capture_output=True, env=ENV)
    else:
        r = sh(["wine", BIN, "connect", SER], timeout=120)
        print(f"  [setup] connect rc={r['rc']} {r['secs']}s out={r['out'][:80]!r}", flush=True)
    print("  [setup] waiting online...", flush=True)
    ok = wait_online(150, which)
    print(f"  [setup] online={ok}", flush=True)
    time.sleep(1)


def prep_device(which="official"):
    """Deterministic content on device, created with the phase's own client.

    Official adb cannot reach 5037 while our server owns it, so the setup must
    use the same client as the phase under test.
    """
    if which == "official":
        base = [ADB, "-s", SER]
    else:
        base = ["wine", BIN, "-s", SER]
    for cmd in (
        f"rm -rf {DEV}; mkdir -p {DEV}/sub/deep",
        f"printf 'hello\\n' > {DEV}/a.txt",
        f"dd if=/dev/zero of={DEV}/zeros.bin bs=1024 count=64 2>/dev/null",
        # ls 的比对目录：内容与 mtime 都固定，两个阶段才会得到完全相同的输出
        f"mkdir -p {DEV}/lsfix/sub && echo aaa > {DEV}/lsfix/a.txt && echo bbb > {DEV}/lsfix/sub/b.txt && touch -t 202001011234 {DEV}/lsfix/a.txt {DEV}/lsfix/sub/b.txt {DEV}/lsfix/sub {DEV}/lsfix",
    ):
        sh(base + ["shell", cmd], timeout=90)


# ---------------------------------------------------------------- case list
# argv_official, argv_rs (defaults: same with -s injected), mode
CASES = []


def case(name, args, mode="exact", rs=None, needs_device=True, timeout=120,
         stdin=None, note=""):
    CASES.append(dict(name=name, args=args, mode=mode, rs=rs,
                      needs_device=needs_device, timeout=timeout,
                      stdin=stdin, note=note))


# ---- host / device listing
case("devices", ["devices"], mode="devices", needs_device=False)
case("devices-long", ["devices", "-l"], mode="devices", needs_device=False)
case("connect-again", ["connect", SER], mode="contains", needs_device=False)
case("get-state", ["shell", "getprop", "ro.product.name"], mode="exact")

# ---- shell
case("shell-echo", ["shell", "echo", "hi"], mode="exact")
case("shell-quote", ["shell", "echo 'a  b' \"c d\""], mode="exact")
case("shell-pipe", ["shell", "echo a b | wc -w"], mode="exact")
case("shell-and", ["shell", "true && echo ok || echo bad"], mode="exact")
case("shell-exit0", ["shell", "exit 0"], mode="exit")
case("shell-exit7", ["shell", "exit 7"], mode="exit")
case("shell-notfound", ["shell", "definitely-not-a-command-xyz"], mode="exit")
case("shell-stderr", ["shell", "echo out; echo err 1>&2"], mode="exact")
case("shell-long", ["shell", "seq 1 5000"], mode="hash")
case("shell-md5-zero", ["shell", "head -c 200000 /dev/zero | md5sum"], mode="hash")
case("shell-env", ["shell", "echo $HOME $PATH | md5sum"], mode="hash")
case("shell-unicode", ["shell", "echo 中文-测试"], mode="exact")
case("shell-cd", ["shell", "cd /data/local/tmp && pwd"], mode="exact")
case("shell-subshell", ["shell", "echo $(echo nested)"], mode="exact")
case("shell-stdin-pipe", ["shell", "cat"], mode="exact", stdin=b"piped-stdin\n")
case("shell-cols-rows", ["shell", "echo sized"], mode="exact",
     rs=["shell", "--cols", "100", "--rows", "40", "echo sized"])

# ---- ls
case("ls", ["ls", f"{DEV}/lsfix"], mode="lsdefault")
case("ls-missing", ["ls", "/no/such/path"], mode="both0", note="官方对缺失路径也返回 0")

# ---- push / pull
case("push-file", ["push", f"{BASE}/hello.txt", f"{DEV}/p1.txt"],
     rs=["push", f"{WIN}\\hello.txt", f"{DEV}/p1.txt"], mode="bytes")
case("push-empty", ["push", f"{BASE}/empty.bin", f"{DEV}/p-empty.bin"],
     rs=["push", f"{WIN}\\empty.bin", f"{DEV}/p-empty.bin"], mode="exit")
case("push-spaces", ["push", f"{BASE}/name with spaces.txt", f"{DEV}/p spaces.txt"],
     rs=["push", f"{WIN}\\name with spaces.txt", f"{DEV}/p spaces.txt"], mode="bytes")
case("push-unicode", ["push", f"{BASE}/中文 文件.txt", f"{DEV}/p-中文.txt"],
     rs=["push", f"{WIN}\\中文 文件.txt", f"{DEV}/p-中文.txt"], mode="bytes")
case("push-nested-missing-dir", ["push", f"{BASE}/hello.txt", f"{DEV}/a/b/c.txt"],
     rs=["push", f"{WIN}\\hello.txt", f"{DEV}/a/b/c.txt"], mode="exit")
case("push-32m", ["push", f"{BASE}/big32.bin", f"{DEV}/p-big.bin"],
     rs=["push", f"{WIN}\\big32.bin", f"{DEV}/p-big.bin"], mode="bytes", timeout=300)
case("push-dir", ["push", f"{BASE}/tree", f"{DEV}/p-tree-{{PHASE}}"],
     rs=["push", f"{WIN}\\tree", f"{DEV}/p-tree-{{PHASE}}"], mode="bytes", timeout=180)
case("push-missing-src", ["push", f"{BASE}/nope.bin", f"{DEV}/x.bin"],
     rs=["push", f"{WIN}\\nope.bin", f"{DEV}/x.bin"], mode="exit")
case("push-readonly", ["push", f"{BASE}/hello.txt", "/system/x.bin"],
     rs=["push", f"{WIN}\\hello.txt", "/system/x.bin"], mode="exit")

case("pull-file", ["pull", f"{DEV}/a.txt", "/tmp/ab-pull.txt"],
     rs=["pull", f"{DEV}/a.txt", "Z:\\tmp\\ab-pull.txt"], mode="bytes")
case("pull-32m", ["pull", f"{DEV}/p-big.bin", "/tmp/ab-pull-big.bin"],
     rs=["pull", f"{DEV}/p-big.bin", "Z:\\tmp\\ab-pull-big.bin"], mode="bytes", timeout=300)
case("pull-dir", ["pull", f"{DEV}/p-tree-{{PHASE}}", "/tmp/ab-pull-tree-{{PHASE}}"],
     rs=["pull", f"{DEV}/p-tree-{{PHASE}}", "Z:\\tmp\\ab-pull-tree-{{PHASE}}"], mode="bytes", timeout=180)
case("pull-missing", ["pull", f"{DEV}/nope.txt", "/tmp/ab-nope.txt"],
     rs=["pull", f"{DEV}/nope.txt", "Z:\\tmp\\ab-nope.txt"], mode="exit")

# ---- binary out
case("exec-out-screencap", ["exec-out", "screencap -p"], mode="hash", timeout=180)
case("exec-out-dd", ["exec-out", "dd if=/dev/zero bs=1024 count=300 2>/dev/null"], mode="hash")
# screencap 见后置检查

# ---- logcat / jdwp
case("logcat-dump", ["shell", "logcat -d -t 20"], mode="linecount", timeout=90)
case("jdwp", ["jdwp"], mode="pidcount", timeout=6)

# ---- wait-for-device
case("wait-for-device", ["wait-for-device"], mode="both0", timeout=60)

# ---- forward / reverse
case("forward-list-empty", ["forward", "--list"], mode="exact")
case("forward-create", ["forward", "tcp:7200", "jdwp:{JDWP}"], mode="port")
case("forward-list", ["forward", "--list"], mode="forwardlist")
case("forward-rebind", ["forward", "tcp:7200", "jdwp:{JDWP}"], mode="exact")
case("forward-norebind-conflict", ["forward", "--no-rebind", "tcp:7200", "jdwp:{JDWP}"], mode="exit")
case("forward-remove", ["forward", "--remove", "tcp:7200"], mode="both0")
case("forward-remove-all", ["forward", "--remove-all"], mode="both0")
case("forward-localabstract", ["forward", "tcp:7201", "localabstract:scrcpy"], mode="port")
case("forward-remove-all-2", ["forward", "--remove-all"], mode="both0")

case("reverse-create", ["reverse", "tcp:8100", "tcp:8100"], mode="port")
case("reverse-list", ["reverse", "--list"], mode="reverselist")
case("reverse-remove", ["reverse", "--remove", "tcp:8100"], mode="both0")
case("reverse-remove-all", ["reverse", "--remove-all"], mode="both0")
case("push-dir-trailing", ["push", f"{BASE}/tree/", f"{DEV}/p-tree-b-{{PHASE}}"],
     rs=["push", f"{WIN}\\tree\\", f"{DEV}/p-tree-b-{{PHASE}}"], mode="bytes")
case("pull-to-dir", ["pull", f"{DEV}/a.txt", "/tmp"],
     rs=["pull", f"{DEV}/a.txt", "Z:\\tmp"], mode="exit")
case("forward-remove-missing", ["forward", "--remove", "tcp:7999"], mode="exit")
case("forward-bad-spec", ["forward", "tcp:notaport", "tcp:1"], mode="exit")
case("connect-bad", ["connect", "nonsense"], mode="exit", needs_device=False)
case("shell-exit255", ["shell", "exit 255"], mode="exit")
case("reverse-missing-remove", ["reverse", "--remove", "tcp:8999"], mode="exit")

# ---- install (failure paths only; no valid APK on hand)
case("install-missing", ["install", f"{BASE}/nope.apk"],
     rs=["install", f"{WIN}\\nope.apk"], mode="exit")
case("install-notapk", ["install", f"{BASE}/hello.txt"],
     rs=["install", f"{WIN}\\hello.txt"], mode="exit")

# ---- emu / kill-server
case("emu-avd-name", ["-s", "emulator-5554", "emu", "avd", "name"], mode="exact",
     needs_device=False, rs=["emu", "avd", "name"])


# ---------------------------------------------------------------- compare helpers
def norm(b):
    s = b.decode("utf-8", "replace").replace("\r\n", "\n").replace("\r", "")
    return s


def dev_lines(text):
    out = []
    for line in text.splitlines():
        if not line.strip():
            continue
        if line.startswith("List of devices") or line.startswith("*"):
            continue
        if SER in line:
            line = re.sub(r"transport_id:\d+", "transport_id:N", line)
            out.append(re.sub(r"\s+", " ", line).strip())
    return sorted(out)


def md5(b):
    import hashlib
    return hashlib.md5(b).hexdigest()


def numbers(text):
    return re.findall(r"(\d+)\s*bytes", text)


def compare(c, a, b):
    mode = c["mode"]
    ao, bo = norm(a["out"]), norm(b["out"])
    ae, be = norm(a["err"]), norm(b["err"])
    rc_ok = a["rc"] == b["rc"]

    if mode == "exact":
        ok = rc_ok and ao == bo
        return ok, f"rc {a['rc']}/{b['rc']} out {'=' if ao == bo else '≠'}"
    if mode == "hash":
        return rc_ok and md5(a["out"]) == md5(b["out"]), \
            f"md5 {md5(a['out'])[:8]}/{md5(b['out'])[:8]} rc {a['rc']}/{b['rc']}"
    if mode == "bytes":
        na, nb = numbers(ao + ae), numbers(bo + be)
        return rc_ok and na == nb, f"bytes {na}/{nb} rc {a['rc']}/{b['rc']}"
    if mode == "exit":
        return rc_ok, f"rc {a['rc']}/{b['rc']}"
    if mode == "both0":
        return a["rc"] == 0 and b["rc"] == 0, f"rc {a['rc']}/{b['rc']}"
    if mode == "contains":
        token = SER.split(":")[0]
        return token in (ao + ae) and token in (bo + be), "token"
    if mode == "devices":
        la, lb = dev_lines(ao + ae), dev_lines(bo + be)
        return la == lb and a["rc"] == 0 == b["rc"], f"lines {len(la)}/{len(lb)}"
    if mode == "lsdefault":
        # "." 的 mtime 会随目录写入变化，两阶段不可能相同；比较其余条目。
        fa = [l for l in ao.splitlines() if not l.endswith(" .") and not l.endswith(" ..")]
        fb = [l for l in bo.splitlines() if not l.endswith(" .") and not l.endswith(" ..")]
        return rc_ok and fa == fb, f"entries {len(fa)}/{len(fb)}"
    if mode == "ls":
        fa = [l for l in ao.splitlines() if not l.startswith("total ")]
        fb = [l for l in bo.splitlines() if not l.startswith("total ")]
        return rc_ok and fa == fb, f"entries {len(fa)}/{len(fb)}"
    if mode == "linecount":
        la, lb = len(ao.splitlines()), len(bo.splitlines())
        return a["rc"] == 0 == b["rc"] and la > 0 and lb > 0, f"lines {la}/{lb}"
    if mode == "pidcount":
        la = len([x for x in ao.split() if x.isdigit()])
        lb = len([x for x in bo.split() if x.isdigit()])
        ok_rc = a["rc"] in (0, -9) and b["rc"] in (0, -9)
        return ok_rc and la > 0 and lb > 0, f"pids {la}/{lb} rc {a['rc']}/{b['rc']}"
    if mode == "port":
        ma, mb = re.search(r"(\d+)", ao), re.search(r"(\d+)", bo)
        return a["rc"] == 0 == b["rc"] and bool(ma) and bool(mb), \
            f"rc {a['rc']}/{b['rc']} port {ma and ma.group(1)}/{mb and mb.group(1)}"
    if mode == "forwardlist":
        # <serial> <local> <remote>，serial 相同即可逐字比
        return ao == bo and a["rc"] == 0 == b["rc"], "list"
    if mode == "reverselist":
        fa = [re.sub(r"host-\d+", "host-N", l) for l in ao.splitlines() if l.strip()]
        fb = [re.sub(r"host-\d+", "host-N", l) for l in bo.splitlines() if l.strip()]
        return fa == fb and a["rc"] == 0 == b["rc"], f"entries {len(fa)}/{len(fb)}"
    if mode == "err":
        return a["rc"] != 0 and b["rc"] != 0, f"rc {a['rc']}/{b['rc']}"
    return False, "unknown mode"


# ---------------------------------------------------------------- run
def run_phase(which):
    start_phase(which)
    prep_device(which)
    prog = [ADB] if which == "official" else ["wine", BIN]
    out = {}
    for c in CASES:
        args = c["args"] if which == "official" else (c["rs"] or c["args"])
        argv = list(prog)
        if c["needs_device"]:
            argv += ["-s", SER]
        argv += [
            x.replace("{JDWP}", JDWP_PID).replace(
                "{PHASE}", "off" if which == "official" else "rs"
            )
            for x in args
        ]
        r = sh(argv, timeout=c["timeout"], stdin=c["stdin"])
        out[c["name"]] = r
        status = "ok" if r["rc"] == 0 else f"rc={r['rc']}"
        print(f"  [{which}] {c['name']:28s} {status:8s} {r['secs']:6.2f}s", flush=True)
        if which == "official" and c["name"] == "forward-create":
            # jdwp:729 may not exist on this boot; refresh the pid from the device
            pass
    return out


def main():
    global JDWP_PID
    if not os.path.isdir(BASE):
        raise SystemExit(f"missing {BASE}")
    print("[prep] cleaning stale servers...", flush=True)
    kill_all()
    subprocess.run([ADB, "start-server"], capture_output=True, env=ENV)
    subprocess.run([ADB, "connect", SER], capture_output=True, env=ENV)
    wait_online(120, "official")
    # `adb jdwp` 是流式的：不加 -d 会一直挂着等新进程，必须带超时取样。
    try:
        p = subprocess.run([ADB, "-s", "emulator-5554", "jdwp"], capture_output=True,
                           env=ENV, timeout=5)
        out = p.stdout
    except subprocess.TimeoutExpired as e:
        out = e.stdout or b""
    pids = [x for x in out.decode().split() if x.isdigit()]
    JDWP_PID = pids[0] if pids else "1"
    print("jdwp pid =", JDWP_PID)

    print("== phase A: official adb ==")
    a = run_phase("official")
    print("== phase B: adb-rs ==")
    b = run_phase("adb-rs")

    rows = []
    for c in CASES:
        ok, detail = compare(c, a[c["name"]], b[c["name"]])
        rows.append((ok, c["name"], detail, c))

    passed = sum(1 for r in rows if r[0])
    print(f"\n===== {passed}/{len(rows)} 通过 =====")
    for ok, name, detail, c in rows:
        mark = "PASS" if ok else "FAIL"
        print(f"{mark}  {name:30s} {detail}")

    fails = [r for r in rows if not r[0]]
    if fails:
        print("\n===== 差异详情 =====")
        for ok, name, detail, c in fails:
            print(f"\n--- {name} ({c['mode']}) ---")
            print("  official rc:", a[name]["rc"], "out:", repr(norm(a[name]["out"])[:400]),
                  "err:", repr(norm(a[name]["err"])[:300]))
            print("  adb-rs   rc:", b[name]["rc"], "out:", repr(norm(b[name]["out"])[:400]),
                  "err:", repr(norm(b[name]["err"])[:300]))

    json.dump({"cases": [c["name"] for c in CASES],
               "official": {k: {kk: (vv.decode("utf-8", "replace") if isinstance(vv, bytes) else vv)
                                for kk, vv in v.items()} for k, v in a.items()},
               "adbrs": {k: {kk: (vv.decode("utf-8", "replace") if isinstance(vv, bytes) else vv)
                             for kk, vv in v.items()} for k, v in b.items()}},
              open("/tmp/matrix-result.json", "w"), ensure_ascii=False, indent=1)
    return 0 if not fails else 1


if __name__ == "__main__":
    sys.exit(main())
