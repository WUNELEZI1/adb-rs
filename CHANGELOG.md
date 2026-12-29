# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Cross-platform USB transport: native WinUSB stays the Windows high-speed path; Linux and
  macOS use the pure-Rust `nusb` backend (usbfs on Linux, IOKit on macOS).
- `sendrecv_v2` dry-run push (`push -n` / `--dry-run`).
- Push support for symbolic links, preserving link timestamps.
- `track-app` command with protobuf decoding and `track-devices` protobuf output formats
  (`--proto-binary`, `--proto-text`).
- `server-status` command and host feature reporting.
- Streamed installation for APEX packages (`install <file>.apex`).
- TLS 1.3 wireless-debugging transport (`A_STLS`) with automatic reconnect.

### Changed
- Protobuf wire codec implemented in-tree with no additional dependencies.
- `nusb` is vendored for non-Windows targets; Windows builds keep the in-tree WinAPI/WinUSB
  FFI and add no third-party registry crates.
- LZ4 streaming compression now comes from the shared `fs_toolkit-rs` sibling crate; the
  in-tree codec copy was removed. Wire format and CLI behavior are unchanged.

### Fixed
- ADB AUTH signature encoding now matches the device-side RSA/SHA-1 verification
  format, fixing USB debugging authorization.
- TCP devices that disconnect are reported as `offline` and reconnected automatically.
- USB bulk-OUT chunking and ZLP handling now use the OUT endpoint's maximum packet size.
- Improved SYNC `STAT`/`STA2` error handling and CNXN max-payload advertisement.
- WinUSB bulk-IN/OUT transfers now have bounded timeouts and abort the sibling pipe on
  failure so a dead link cannot leave a reader/writer thread wedged.
- Added malformed/truncated protobuf decoding regression tests.

## [0.1.1] - 2026-12-12

### Added
- `ANDROID_ADB_SERVER_PORT` overrides the daemon port, matching AOSP adb.
- Expanded end-to-end protocol tests covering push/pull v1/v2/LZ4, `ls_v2`, shell,
  `install-multiple`, `--debug` traces and error paths.
- LZ4 compression for `push`/`pull` (`-z lz4`) with an in-tree frame codec and feature gating.
- `ls_v2` (`LIS2`/`DNT2`) support with feature gating.
- `backup` / `restore` commands.

### Changed
- Added a native Windows unit-test job and an Android emulator end-to-end job to CI.
- Refactored command and transport modules into focused files with no behaviour change.
- `install-multiple` streams each split to `pm install-write` stdin in 64 KiB chunks,
  keeping client memory usage bounded for large APKs.
- `--debug` enables per-message trace logging.
- LZ4 decompression and ADB write-path performance improved.
- In-tree HMAC-SHA256, HKDF-SHA256 and AES-128-GCM replace external crates.
- English is the default output language; use `--language` or `ADB_LANG` to switch.
- Pull throughput improved via batched server forwarding and local writes.
- README available in English, Simplified Chinese and Russian.

### Fixed
- `data_check` uses the AOSP byte-sum instead of CRC-32 (fixes connections to Android < 11).
- `shell` falls back to v1 on devices without `shell_v2`.
- Pairing key exporter label corrected.

## [0.1.0] - 2026-12-06

### Added
- Initial public snapshot: client/server, USB and TCP transports, shell/push/pull/sync,
  forward/reverse, install/uninstall, mdns, pairing.
