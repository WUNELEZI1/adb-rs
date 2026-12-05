#!/bin/bash
# 用法: compare-with-adb.sh <serial>
#   例: compare-with-adb.sh 127.0.0.1:6555     # 经 scripts/adb-tap.py 代理
# 前置: 设备已授权、5037 上没有别的 server、adb-rs 已构建为 Windows 目标。
set -u
SER="${1:?usage: compare-with-adb.sh <serial>}"
BIN="${ADB_RS_EXE:-target/x86_64-pc-windows-gnu/release/adb-rs.exe}"
export WINEPREFIX="${WINEPREFIX:-$HOME/.wine}"
export ADB_RS_SERVER_LOG="${ADB_RS_SERVER_LOG:-/tmp/adbrs-server.log}"

run_both() {  # $1 = 描述, 其余 = 参数
  local desc=$1; shift
  printf '%-22s' "$desc"
  local a b
  a=$(timeout 60 adb -s "$SER" "$@" 2>&1 | tr -d '\r')
  b=$(timeout 90 wine "$BIN" -s "$SER" "$@" 2>&1 | tr -d '\r')
  if [ "$a" = "$b" ]; then echo "same   | $(echo "$a" | head -1)"; else
    echo "DIFF"; echo "  adb:    $a"; echo "  adb-rs: $b"; fi
}

echo "== 官方 adb 与 adb-rs 同一设备逐项比对 =="
adb kill-server >/dev/null 2>&1; sleep 1; adb start-server >/dev/null 2>&1
timeout 30 adb connect "$SER" >/dev/null 2>&1
sleep 1
# 先让 adb-rs 也连上同一设备
adb kill-server >/dev/null 2>&1; pkill -f '[a]db-rs.exe server' 2>/dev/null; sleep 1
timeout 60 wine "$BIN" connect "$SER" >/dev/null 2>&1
adb kill-server >/dev/null 2>&1; sleep 1; adb start-server >/dev/null 2>&1
timeout 30 adb connect "$SER" >/dev/null 2>&1
sleep 1

run_both "shell echo"   shell 'echo hi'
run_both "shell uname"  shell 'uname -r'
run_both "ls"           shell 'ls /data/local/tmp'
echo "== 完成 =="
