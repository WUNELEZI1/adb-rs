# adb-rs

**A self-contained ADB client and server in pure Rust — no `adb.exe`, no DLLs, no async runtime. Windows, Linux and macOS.**

[![CI](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#requirements)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-8%20crypto%20%2B%20fs-toolkit-blue.svg)](#dependencies)
[![Tests](https://img.shields.io/badge/tests-143%20passing-success.svg)](#testing)

**Languages:** English · [简体中文](README.zh-CN.md) · [Русский](README.ru.md)

---

## Why adb-rs

`adb-rs` speaks the ADB wire protocol itself — it does not shell out to Google's `adb.exe` and does
not link against `AdbWinApi.dll` or `libusb`. It ships as a single ~1 MB executable that builds and
runs offline from a vendored dependency tree.

It is built for people who need ADB behaviour to be **exactly** the same as the official tool,
verified frame by frame rather than "close enough":

- **Wire-level protocol parity.** 24-byte message header, CNXN/AUTH/OPEN/OKAY/FAIL/WRTE/CLSE,
  `A_VERSION_SKIP_CHECKSUM`, and the AOSP *byte-sum* `data_check` (not CRC-32) used by legacy adbd.
- **Feature negotiation, not assumptions.** `shell_v2`, `stat_v2`, `sendrecv_v2` and `ls_v2` are
  used only when the device advertises them; Android 5.0 falls back to the v1 services.
- **Wireless debugging pairing.** Full `pair` implementation: TLS 1.3 + SPAKE2 (edwards25519) +
  AES-128-GCM, including the BoringSSL `"adb-label\0"` exporter label that trips most
  reimplementations.

## Features

| Area | What you get |
| --- | --- |
| Transport | USB: native WinUSB/`androidusb.sys` on Windows, `nusb` (usbfs/IOKit) on Linux/macOS; ADB over TCP |
| Protocol | CNXN/AUTH/OPEN/WRTE/OKAY/CLSE/FAIL, host services, forward and reverse; `A_STLS` TLS 1.3 wireless-debugging transport with auto-reconnect |
| File transfer | SYNC v1 and v2 (`sendrecv_v2`, `stat_v2`, LZ4 via `-z lz4`), recursive push/pull, symlinks, `--sync`, dry-run (`-n`), `-a` |
| Shell | `shell_v2` with stdout/stderr separation and exit codes, PTY, stdin forwarding |
| Pairing | Android 11+ `pair` over TLS 1.3 + SPAKE2 + AES-128-GCM; paired key works for TLS wireless `connect` |
| Discovery | `mdns check` / `mdns services` (mDNS PTR/SRV/A) |
| i18n | English by default; `--language` / `ADB_LANG` for zh-CN, fr, ru, es, ar |
| Extras | `backup`/`restore`, `install-multiple`, streamed APEX install, `bugreport`, `sideload`, `keygen`, `emu`, `server-status`, `track-devices`/`track-app` protobuf |

## Quick start

```bat
:: list devices (USB and TCP)
adb-rs.exe devices -l

:: shell, push, pull
adb-rs.exe -s <serial> shell "getprop ro.build.version.release"
adb-rs.exe -s <serial> push .\app.apk /data/local/tmp/app.apk
adb-rs.exe -s <serial> pull /data/local/tmp/log.txt .\log.txt

:: wireless debugging: pair once, then connect
adb-rs.exe pair 192.168.1.42:37123
adb-rs.exe connect 192.168.1.42:5555
```

## Command reference

```
devices [-l]                 list devices (-l: product/model/device/transport_id)
connect <host:port>          connect to a TCP device
disconnect [host:port]       drop one or all TCP devices
shell [cmd...]               interactive shell or one command (shell v2)
push [-n] [--sync] [-z lz4] <local> <remote>   push files, directories or symlinks
pull <remote> <local>        pull files or directories
install [-rdsg] [--instant] <apk|apex>
install-multiple <apk>...    split-APK install
uninstall [-k] <pkg>
bugreport [path]             capture and pull a bug report
sync [-l] [partition...]     push $ANDROID_PRODUCT_OUT partitions
logcat / screencap / ls / jdwp
forward / reverse            port forwarding (list/remove/remove-all)
usb / reconnect / attach / detach
remount / disable-verity / enable-verity
keygen <file>                generate an ADB key pair
mdns check|services          wireless-debugging discovery
pair <host:port> [code]      wireless debugging pairing
sideload <zip>
root / unroot / reboot [mode] / tcpip <port>
emu <cmd>                    emulator console
wait-for-device [kind]       wait until online (device|usb|local)
backup / restore             legacy app-data backup (Android 12+ deprecated)
start-server / kill-server
```

Run `adb-rs.exe --help` for the full list in the active language.

## Architecture

```
+-----------+      host protocol (5037)      +-------------+      ADB protocol      +--------+
|  adb-rs   | <---------------------------> | adb-rs      | <-------------------> | adbd   |
|  client   |                                | server      |   USB / TCP           | device |
+-----------+                                +-------------+                       +--------+
                                                   |
                                        transport actor per device
                                        (single event queue, sync runtime)
```

- `src/cli.rs` — hand-written argument parser and the `Commands` enum (no clap).
- `src/command/` — one module per subcommand family (`push`/`pull`/`ls`, `install`/`uninstall`,
  `shell`, `sync`, `backup`/`restore`, host queries, ...).
- `src/runtime.rs` — a ~260-line synchronous runtime (`Mutex + Condvar`): bounded mpsc, oneshot,
  `Notify`, duplex pipes. Replaces tokio entirely.
- `src/winapi.rs` — hand-written Win32 FFI with compile-time layout assertions for x86/x64.
- `src/transport/` — ADB framing, handshake, feature negotiation, stream multiplexing.
- `src/server/` — host service dispatcher, forward/reverse, `host-serial:` parsing.
- `src/protocol/` — SYNC v1/v2, shell v2 frames, push/pull, exec.
- `src/pair/` — TLS 1.3, SPAKE2, X.509, pairing packets.

## Compatibility with AOSP adb

Differences were found and fixed by capturing the official adb wire bytes and replaying them, not
by guessing. Highlights:

- `data_check` is a **wrapping byte sum**, not CRC-32. Legacy adbd (API < 30) validates it; using
  CRC-32 makes the handshake fail silently. Fixed and pinned by a regression test.
- `shell,v2:` is rejected with `CLSE` by devices that do not advertise `shell_v2`; adb-rs now
  negotiates down to `shell:`.
- `ls_v2` uses `LIS2`/`DNT2` with a **72-byte** fixed header, not 68.
- `backup`/`restore` service strings are `backup: '-all' '-apk'` and `restore:` (not base64).
- Split-aware pulls and pushes keep file hashes identical to the official tool.

Verified against the official adb on API 21/27/30/36 emulators and a real adbd: the 63-case command
matrix matches, file hashes match, and `ls` output is byte-identical.

## Requirements

- Windows 10/11 (x86/x64), Linux, or macOS.
- Windows: the ADB interface must be bound to WinUSB (standard when USB debugging is enabled);
  this is the native high-speed backend.
- Linux: grant access to `/dev/bus/usb` (e.g. a udev rule `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`).
  macOS: no extra permission setup for USB devices.
- No runtime DLLs beyond the Windows system libraries on Windows; Linux/macOS builds use the
  vendored pure-Rust `nusb` crate for USB.

## Building

```bash
# offline build; dependencies are vendored
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# Release targets (MSVC; no MinGW toolchain needed)
cargo +nightly build --release --target x86_64-pc-windows-msvc --offline
cargo +nightly build --release --target i686-pc-windows-msvc  --offline

# GNU targets, only used to run the test suite under wine from Linux
cargo +nightly build --release --target x86_64-pc-windows-gnu --offline
cargo +nightly build --release --target i686-pc-windows-gnu  --offline
```

### Dependencies

Eight pure-Rust cryptography crates (`rsa`, `pkcs1`, `pkcs8`, `crypto-bigint`, `sha1`,
`sha2`, `curve25519-dalek`, `rand`) — no C toolchain, no OpenSSL, no async runtime — plus the
shared sibling [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs) crate for LZ4
streaming compression. On Windows USB uses only the in-tree FFI; Linux/macOS additionally use
the vendored pure-Rust `nusb` crate with its transitive dependencies. HMAC-SHA256, HKDF-SHA256
and AES-128-GCM are implemented in-tree (`src/crypto`) on top of the `sha2` primitive.
Everything else (CLI parser, error layer, logging, hex, FFI, channels, ADB protocol) lives here.

## Testing

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 134 tests (116 unit + 11 e2e + 7 features)
```

`tests/e2e.rs` drives the compiled binary against `scripts/fake-adbd.py`, a small Python stub
that implements CNXN, `sync:` (v1/v2, LZ4, ls_v2) and a minimal shell, so push/pull/ls/shell and
`install-multiple` are covered without hardware. Each test gets its own fake device and its own
daemon port (`ANDROID_ADB_SERVER_PORT`, same override as AOSP adb) and skips cleanly when Python
is unavailable. The stub can also be used by hand:

```bash
python3 scripts/fake-adbd.py --port 0 --root /tmp/fake-root --verbose
ANDROID_ADB_SERVER_PORT=15037 adb-rs connect 127.0.0.1:<printed port>
```

`scripts/vusb/run_matrix.py` provides a Wine virtual-USB matrix (normal, off-brand/non-standard
endpoints, mixed IN/OUT packet sizes, CDC-ACM serial rejection, AUTH known/first-time approval,
TCP control) against both adb-rs and official adb.

CI (`.github/workflows/ci.yml`) runs Linux lint/unit/e2e (`check`), native Windows unit tests
(`windows-test`), macOS tests (`macos-test`), Windows x64/x86 builds, and a real Android emulator end-to-end job
(`emulator-e2e`) on API 21 and API 36: `scripts/emulator-e2e.sh` drives the emulator's adbd
through `connect 127.0.0.1:<port>` with push/pull (v1/v2/LZ4), ls and shell assertions. Tagged
releases are handled by `release.yml` and remain build-and-publish only.

## Known limitations

- Compression is **LZ4 only** (`push`/`pull -z lz4`). Brotli and Zstandard are rejected with an
  explicit error instead of silently falling back to an uncompressed transfer. Encoder and decoder
  are self-contained pure Rust with no new crates: ~580 MB/s compress and ~1050 MB/s decompress on a
  16 MiB mixed payload, so the USB link stays the bottleneck.
- `adb ls -l`'s `total` line is byte-derived; `st_blocks` is not available over SYNC v1.
- `backup`/`restore` exist for command parity, but Android 12+ deprecated them and requires GUI
  confirmation (10 s timeout).
- Windows USB uses the native WinUSB backend and is exercised under Wine with a WinUSB/SetupAPI shim + virtual device (`scripts/vusb/`); a physical Windows host is still recommended before release because `WinUSB.sys`, real PnP events and firmware quirks are not simulated. Linux/macOS USB uses `nusb`, compiled and type-checked for both targets in CI; real-device USB validation on those OSes is still recommended.
- adb-rs and official adb both bind `127.0.0.1:5037`; run them one at a time.

## License

MIT — see [LICENSE](LICENSE).
