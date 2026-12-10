# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- LZ4 compression for `push`/`pull` (`-z lz4`): a self-contained LZ4 frame encoder/decoder
  (no new crates), negotiated through `sendrecv_v2_lz4` and the `SyncFlag` bits.
- `ls_v2` (`LIS2`/`DNT2`) with feature gating; recursive pulls reuse DENT2 metadata.
- `backup` / `restore` commands with wire-compatible service strings.
- USB real-device verification checklist (`docs/usb-real-device-checklist.md`).

### Changed
- English is now the default output language; the system locale is no longer auto-detected.
  Use `--language` or `ADB_LANG` to switch. All source comments and diagnostics are English.
- Pull throughput improved ~2.2x (batched server forwarding and local writes).
- README rewritten in English with Simplified Chinese and Russian translations.

### Fixed
- `data_check` now uses the AOSP byte-sum instead of CRC-32 (fixes connections to Android < 11).
- `shell` falls back to v1 on devices without `shell_v2`.
- Pairing works end-to-end (TLS exporter label `adb-label\0`).

## [0.1.0] - 2026-12-06

### Added
- Initial public snapshot: client/server, USB and TCP transports, shell/push/pull/sync,
  forward/reverse, install/uninstall, mdns, pairing, 88 unit tests.
