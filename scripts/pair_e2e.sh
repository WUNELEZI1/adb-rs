#!/bin/bash
# 无线调试配对（pair）端到端复跑脚本。
#
# 前置条件：
#   - Android 11+ userdebug 模拟器（如 pairtest AVD）已启动且 boot_completed=1
#   - 官方 adb server 在 5037 运行（用于 service call + forward）
#   - Wine + 已编译的 adb-rs.exe（x86_64-pc-windows-gnu）
#   - 关键：不要 adb root（重启 adbd 会破坏 framework 配对服务状态）
#
# 流程：disable -> QR 方式启动配对（密码可控）-> 从 /proc/net/tcp{,6} 找新端口
#       -> adb forward 映射到宿主 -> adb-rs pair -> 验证免授权 connect
set -u
export PATH=/workspace/android-sdk/platform-tools:$PATH
ADB=adb
S=${SERIAL:-emulator-5554}
export WINEPREFIX=${WINEPREFIX:-/workspace/.wine} WINEDEBUG=-all
EXE=${ADB_RS_EXE:-/workspace/adb-rs/target/x86_64-pc-windows-gnu/release/adb-rs.exe}
CODE=${PAIR_CODE:-testpass123}
HOSTPORT=${HOST_PORT:-15554}

listen_ports() {
  "$ADB" -s "$S" shell 'cat /proc/net/tcp /proc/net/tcp6 2>/dev/null' 2>/dev/null \
    | awk '$4=="0A"{print $2}' | sed 's/.*://' \
    | while read -r h; do printf "%d\n" "0x$h"; done | sort -nu
}

echo "=== disable pairing (method 11) ==="
"$ADB" -s "$S" shell 'service call adb 11' >/dev/null 2>&1
sleep 2
before=$(listen_ports | tr '\n' ' ')
echo "ports before: $before"

echo "=== QR pairing (method 9), code=$CODE ==="
"$ADB" -s "$S" shell "service call adb 9 s16 adb-rs-pair s16 $CODE" 2>&1 | tr -d '\r' | head -1

# 轮询新监听端口（配对服务约 8 秒后出现）
newport=""
for _ in $(seq 1 25); do
  sleep 1
  after=$(listen_ports | tr '\n' ' ')
  for p in $after; do
    case " $before " in *" $p "*) ;; *) newport=$p; break;; esac
  done
  [ -n "$newport" ] && break
done
echo "pairing port: ${newport:-NONE}"
[ -z "$newport" ] && { echo "FAIL: no pairing port"; exit 1; }

echo "=== forward tcp:$HOSTPORT -> tcp:$newport ==="
"$ADB" -s "$S" forward --remove-all >/dev/null 2>&1
"$ADB" -s "$S" forward "tcp:$HOSTPORT" "tcp:$newport" | head -1
sleep 1

echo "=== adb-rs pair ==="
if [ "${PAIR_DEBUG:-0}" = "1" ]; then
  export ADB_RS_TLS_DEBUG=1 ADB_RS_SPAKE_DEBUG=1
fi
timeout 90 wine "$EXE" pair "127.0.0.1:$HOSTPORT" "$CODE" >/tmp/pair-result.out 2>&1
rc=$?
cat /tmp/pair-result.out | tail -30
echo "PAIR_RC=$rc"
[ "$rc" -ne 0 ] && exit "$rc"

echo "=== 验证免授权 connect（需官方 server 让出 5037）==="
"$ADB" kill-server >/dev/null 2>&1
for p in $(ps -eo pid,args 2>/dev/null | awk '/adb-rs.*server/ && !/awk/ {print $1}'); do kill -9 "$p" 2>/dev/null; done
pkill -9 -x wineserver64 2>/dev/null
sleep 2
timeout 40 wine "$EXE" connect 127.0.0.1:5555 >/tmp/pair-connect.out 2>&1
cat /tmp/pair-connect.out | head -3
timeout 30 wine "$EXE" -s 127.0.0.1:5555 shell 'echo PAIRED_CONNECT_OK' >/tmp/pair-shell.out 2>&1
cat /tmp/pair-shell.out | head -3
