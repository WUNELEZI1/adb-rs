# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and this project adheres to
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- Feature parity batch: `sendrecv_v2_dry_run_send` (`push -n/--dry-run`), `fixed_push_symlink_timestamp`
  (symlink push with preserved mtime), `track_app` / `app_info` (`track-app`, protobuf decoding),
  `devicetracker_proto_format` (`track-devices [--proto-binary|--proto-text]`),
  `server_status` (`server-status`), `apex` (streamed `install foo.apex`) and `push_sync`
  (`host:host-features`).
- Hand-written protobuf wire codec (`protocol/proto/`) with no new crate dependency.
- `tests/features_e2e.rs`: end-to-end coverage for the new features against `scripts/fake-adbd.py`.
- `scripts/vusb/`: Wine virtual-USB harness (WinUSB/SetupAPI/cfgmgr32 shims + virtual device
  simulator) and `run_matrix.py` matrix run against both adb-rs and official adb — normal,
  off-brand non-standard endpoints, asymmetric IN/OUT packet sizes, CDC-ACM serial rejection,
  AUTH known/first-time approval and TCP control (14/14).
  Reports: `docs/vusb-simulation-2026-12-22.md`, `docs/real-device-audit-2026-12-22.md`.
- `A_STLS` TLS 1.3 wireless-debugging transport: reply to `A_STLS`, client-certificate TLS
  handshake using the real ADB key, encrypted ADB stream, automatic offline state and TCP
  auto-reconnect. Verified against the Android 11 emulator's TLS port.
- Pairing audit hardening: reject non-`ADB_DEVICE_GUID` PeerInfo, enforce the AOSP NUL-reserved
  public-key limit, add 10 s connect / 30 s read timeouts.

### Fixed
- **ADB AUTH signature compatibility**: BoringSSL `RSA_verify(NID_sha1, token, 20, sig)` treats
  the token as a pre-hashed digest (`SHA1 DigestInfo || raw token`); the previous `SHA1(token)`
  signature would be rejected by real adbd when USB debugging authorization is required. Fixed and
  cross-checked against the official adb signature and the virtual-USB AUTH flows.
- TCP transports that die now show `offline` instead of a stale `device`, `get-state` reports
  offline, and the monitor reconnects them automatically.
- USB bulk-OUT chunking/ZLP now uses the OUT endpoint's own `wMaxPacketSize`.
- `fake-adbd.py` parity fixes found by the official-adb control: honour
  `A_VERSION_SKIP_CHECKSUM` (checksum 0), return AOSP-shaped fixed `STAT`/`STA2` structs on
  missing files, and advertise `MAX_PAYLOAD` (1 MiB) instead of 4096 in CNXN.
- `sync_stat_v2` now prints readable errno text, and an all-zero v1 STAT is treated as missing.

## [0.1.1] - 2026-12-12

### Added
- `ANDROID_ADB_SERVER_PORT` overrides the daemon port, matching AOSP adb; this is what lets
  integration tests run isolated daemons without touching 5037.
- `tests/e2e.rs`: 11 end-to-end tests driving the real binary against `scripts/fake-adbd.py`
  (push/pull v1/v2/LZ4, ls_v2, shell v1/v2, install/install-multiple, `--debug` traces, error paths).
- `scripts/fake-adbd.py` grew a minimal shell (stdout/stderr/exit code separation, `pm install*`
  sessions with streamed stdin) and full `sync:` coverage (RECV/RCV2/LIST/LIS2).
- LZ4 compression for `push`/`pull` (`-z lz4`): a self-contained LZ4 frame encoder/decoder
  (no new crates), negotiated through `sendrecv_v2_lz4` and the `SyncFlag` bits.
- `ls_v2` (`LIS2`/`DNT2`) with feature gating; recursive pulls reuse DENT2 metadata.
- `backup` / `restore` commands with wire-compatible service strings.
- USB real-device verification checklist (`docs/usb-real-device-checklist.md`).

### Changed
- CI: added a native Windows unit-test job and a real Android emulator end-to-end job
  (API 21 + API 36, `scripts/emulator-e2e.sh`, KVM-enabled runner); `release.yml` remains
  packaging-only.
- Layout cleanup with no behaviour change: `command/extra.rs` is split into per-subcommand
  modules (`host`, `remount`, `uninstall`, `bugreport`, `sideload`, `sync`, `keygen`, `backup`);
  CLI parsing moved to `src/cli.rs`; `SyncCaps` moved to `protocol/sync.rs`; `src/rt.rs` renamed
  to `src/runtime.rs`; `i18n::t` / `i18n::tr` renamed to `i18n::text` / `i18n::text_args`.
- `install-multiple` streams each split to `pm install-write` stdin in 64 KiB chunks instead of
  `fs::read`-ing the whole APK: client peak RSS is ~3 MiB for a 100 MB APK regardless of size.
- `--debug` now launches the daemon with `RUST_LOG=adb_rs=trace`, so per-message traces are shown.
- LZ4 decompression is ~56% faster (block copies instead of byte-at-a-time, 675 -> 1050 MB/s).
- The ADB write path serializes `WRTE` frames straight from the payload slice instead of building
  an intermediate `AdbMessage`, removing one full-chunk copy per packet.
- HMAC-SHA256 and HKDF-SHA256 now live in `src/crypto`; the `hmac` and `hkdf` crates are gone.
- AES-128-GCM is implemented in-tree (FIPS-197 + SP 800-38D) and replaces the `aes-gcm` crate,
  dropping nine transitive dependencies (`Cargo.lock` 59 -> 50).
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
