#!/usr/bin/env bash
# End-to-end check of the Linux adb-rs binary against a live Android emulator.
#
# Runs inside CI after `reactivecircus/android-emulator-runner` has booted an
# emulator. The official adb is used only to locate/wait for the booted system;
# every protocol assertion is then made by adb-rs itself over its own daemon
# (`ANDROID_ADB_SERVER_PORT` keeps it away from the official daemon on 5037).
set -euo pipefail

BIN="${ADB_RS_BIN:-target/x86_64-unknown-linux-gnu/release/adb-rs}"
if [ ! -x "$BIN" ]; then
  echo "adb-rs binary not found at $BIN (build it first)" >&2
  exit 1
fi

find_adb() {
  local cand resolved
  for cand in "${ADB:-}" adb \
      "${ANDROID_SDK_ROOT:-}/platform-tools/adb" \
      "${ANDROID_HOME:-}/platform-tools/adb" \
      /usr/local/lib/android/sdk/platform-tools/adb; do
    [ -n "$cand" ] || continue
    resolved="$(command -v -- "$cand" 2>/dev/null)" || continue
    if [ -x "$resolved" ]; then
      printf '%s\n' "$resolved"
      return 0
    fi
  done
  return 1
}

ADB="$(find_adb || true)"
if [ -n "$ADB" ]; then
  echo "official adb: $ADB"
fi

export ANDROID_ADB_SERVER_PORT="${ANDROID_ADB_SERVER_PORT:-15377}"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"; "$BIN" kill-server >/dev/null 2>&1 || true' EXIT

# Locate the booted emulator and its TCP adbd port (emulator-NNNN -> NNNN+1).
# Fall back to 127.0.0.1:5555 when platform-tools is unavailable.
DEV=""
API=""
EMU_SERIAL=""
if [ -n "$ADB" ]; then
  "$ADB" wait-for-device
  for _ in $(seq 1 120); do
    booted="$("$ADB" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r\n' || true)"
    [ "$booted" = "1" ] && break
    sleep 2
  done
  if [ "${booted:-}" != "1" ]; then
    echo "emulator did not finish booting (sys.boot_completed != 1)" >&2
    exit 1
  fi
  EMU_SERIAL="$("$ADB" devices | awk '$1 ~ /^emulator-[0-9]+$/ {print $1; exit}')"
  if [ -n "$EMU_SERIAL" ]; then
    port=$(( ${EMU_SERIAL#emulator-} + 1 ))
    DEV="127.0.0.1:$port"
    API="$("$ADB" shell getprop ro.build.version.sdk | tr -d '\r\n')"
  fi
fi
DEV="${DEV:-127.0.0.1:5555}"
echo "testing adb-rs against $DEV (API ${API:-unknown})"

connect_out="$("$BIN" connect "$DEV")"
echo "$connect_out"
case "$connect_out" in
  *"connected to $DEV"*) ;;
  *)
    echo "unexpected connect output" >&2
    exit 1
    ;;
esac

"$BIN" devices | awk -v d="$DEV" '$1 == d && $2 == "device" { ok = 1 } END { exit !ok }'

# shell v2 stdout / exit code (shell_v2 exists on API >= 24; older devices use v1).
MARK="adb-rs-e2e-$RANDOM-$$"
shell_out="$("$BIN" -s "$DEV" shell echo "$MARK" | tr -d '\r\n')"
if [ "$shell_out" != "$MARK" ]; then
  echo "shell echo mismatch: expected '$MARK', got '$shell_out'" >&2
  exit 1
fi
if [ -n "$API" ] && [ "$API" -ge 24 ]; then
  set +e
  "$BIN" -s "$DEV" shell exit 7 >/dev/null 2>&1
  rc=$?
  set -e
  if [ "$rc" -ne 7 ]; then
    echo "shell exit code mismatch: expected 7, got $rc" >&2
    exit 1
  fi
fi

# Small file (v1 path on API < 30 / sync v1 fallback).
printf 'small-v1-payload\n' > "$TMP/small.bin"
"$BIN" -s "$DEV" push "$TMP/small.bin" /data/local/tmp/adb-rs-e2e-small.bin
"$BIN" -s "$DEV" pull /data/local/tmp/adb-rs-e2e-small.bin "$TMP/small.back"
cmp "$TMP/small.bin" "$TMP/small.back"

# 300 KiB random file: v2 transfer when sendrecv_v2 is advertised.
head -c 300000 /dev/urandom > "$TMP/big.bin"
"$BIN" -s "$DEV" push "$TMP/big.bin" /data/local/tmp/adb-rs-e2e-big.bin
"$BIN" -s "$DEV" pull /data/local/tmp/adb-rs-e2e-big.bin "$TMP/big.back"
cmp "$TMP/big.bin" "$TMP/big.back"

# Compressible payload with `-z lz4` (devices without sendrecv_v2_lz4 fall
# back to uncompressed transfer; the bytes must still round-trip).
python3 - "$TMP/rep.bin" <<'PY'
import sys

with open(sys.argv[1], "wb") as fh:
    fh.write(b"ABRACADABRA!" * 25000)
PY
"$BIN" -s "$DEV" push -z lz4 "$TMP/rep.bin" /data/local/tmp/adb-rs-e2e-rep.bin
"$BIN" -s "$DEV" pull -z lz4 /data/local/tmp/adb-rs-e2e-rep.bin "$TMP/rep.back"
cmp "$TMP/rep.bin" "$TMP/rep.back"

# Directory listing (LIS2 on ls_v2 devices, LIST otherwise).
"$BIN" -s "$DEV" ls /data/local/tmp | grep -q 'adb-rs-e2e-big\.bin'

# Pulling a missing path must fail with a non-zero exit code.
if "$BIN" -s "$DEV" pull /data/local/tmp/adb-rs-e2e-missing-"$$" "$TMP/missing" >/dev/null 2>&1; then
  echo "pull of a missing remote file unexpectedly succeeded" >&2
  exit 1
fi

# Clean up device-side fixtures through adb-rs's own shell service.
"$BIN" -s "$DEV" shell rm -f \
  /data/local/tmp/adb-rs-e2e-small.bin \
  /data/local/tmp/adb-rs-e2e-big.bin \
  /data/local/tmp/adb-rs-e2e-rep.bin >/dev/null

echo "emulator e2e passed (API ${API:-unknown}, device $DEV)"
