# ADB feature parity plan

AOSP `transport.cpp` defines 24 features. This file tracks which ones adb-rs
implements, which are deliberately out of scope, and the order the remaining
work should happen in.

Status: **9 / 24 implemented, 4 in progress, 11 planned / out of scope.**

## Implemented

| Feature | Where | Notes |
|---|---|---|
| `shell_v2` | `protocol/shell_v2.rs` | stdout/stderr split, exit code, PTY |
| `stat_v2` | `protocol/sync.rs` | `STA2`, 64-bit size/mtime |
| `ls_v2` | `protocol/sync.rs` | `LIS2`/`DNT2`, 72-byte dent header |
| `sendrecv_v2` | `protocol/push.rs`, `pull.rs` | 1 MiB batching |
| `sendrecv_v2_lz4` | `protocol/lz4.rs` | in-tree LZ4 frame codec |
| `cmd` | proxy | `cmd:` service forwarded verbatim |
| `remount_shell` | `command/extra.rs` | `remount:` service, `-R` for force |
| `devraw` | proxy | arbitrary `raw` services forwarded verbatim |
| `fixed_push_mkdir` | `command/push.rs` | push never sends SEND for a directory |

## Batch 1 — protocol and CLI surface (testable against `scripts/fake-adbd.py`)

| Feature | Work | Size |
|---|---|---|
| `sendrecv_v2_dry_run_send` | `SND2` flags bit `0x8000_0000`; `push --dry-run` stops after the header and DONE | ~80 lines |
| `fixed_push_symlink_timestamp` | push reads `symlink_metadata`, sends the link target with `set_timestamp` | ~120 lines |
| `app_info` | `install --app-info` appends the metadata blob to the install session | ~60 lines |

## Batch 2 — host services and binary formats

| Feature | Work | Size |
|---|---|---|
| `server_status` | `host:server-status` returns the `AdbServerState` stream | ~100 lines |
| `push_sync` | protocol-level incremental push (device-side hash comparison) | ~200 lines |
| `track_app` / `devicetracker_proto_format` | hand-written protobuf wire encoding for `host:track-app` and `track-devices-proto` | ~300 lines |
| `apex` | `install --apex`: APEX is a zip; parse manifest, verify, stage | ~250 lines + `fs_toolkit` zip reader |

## Batch 3 — transport and discovery

| Feature | Work | Blocker |
|---|---|---|
| `delayed_ack` | batch ACKs on USB instead of one credit per packet | needs a real device to validate timing |
| `abb` / `abb_exec` | `abb:` services with fd passing | Windows has no `SCM_RIGHTS`; needs a different channel |
| `openscreen_mdns` | OpenScreen-style TXT records for discovery | independent of the transfer path |

## Compression (belongs in `fs_toolkit-rs`, then ported)

| Feature | Work | Size |
|---|---|---|
| `sendrecv_v2_zstd` | real zstd *encoder* (FSE + Huffman + sequence search). `fs_toolkit` currently emits RAW/RLE only, which is a legal frame with zero compression | 1500–2500 lines |
| `sendrecv_v2_brotli` | full brotli encoder including the 120 KiB static dictionary | 4000+ lines |

Both stay out of scope until the encoder exists upstream: shipping a fake
"compressed" path that produces larger output than the input is worse than
refusing the flag.

## Verification

Every batch must pass:

1. `cargo test` on Linux and under wine (`--target x86_64-pc-windows-gnu`).
2. `scripts/fake-adbd.py` end-to-end: push/pull, with and without `-z lz4`.
3. For wire-level changes, byte comparison against the AOSP implementation.
