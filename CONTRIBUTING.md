# Contributing to adb-rs

Thanks for your interest. This project values **behavioural parity with AOSP adb** and a small,
dependency-free footprint, so contributions are reviewed against those goals.

## Ground rules

- No new dependencies without prior discussion. The crate keeps a minimal, pure-Rust cryptography
  dependency set; protocol logic, CLI parsing, logging and runtime primitives are implemented here.
- Behaviour changes must come with evidence: a wire capture from the official adb, an AOSP source
  reference, or a differential test.
- No vendored code changes without updating the vendor checksums.

## Development setup

```bash
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo
cargo +nightly fmt --all
cargo +nightly clippy --target x86_64-unknown-linux-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline
cargo +nightly build --release --target x86_64-pc-windows-gnu --offline
```

## Pull requests

- Keep commits focused and describe *why* in the message.
- Keep the README and user-facing help in sync when protocol behaviour changes.
- Add or update tests for every behavioural change.
- Run the full gate above before pushing; CI runs the same commands.

## Reporting protocol differences

Please include:

1. Device / emulator API level and the exact command.
2. The official adb version (`adb --version`).
3. Captured frames if possible (`scripts/adb-tap.py`).
4. Expected vs actual output, including exit codes.

## Code style

- English comments and user-facing strings (i18n tables live in `src/i18n.rs`).
- `cargo fmt` clean; no clippy warnings with `-D warnings`.
- Prefer small, focused modules; keep unsafe confined to `src/winapi.rs`.
