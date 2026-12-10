## Summary

What changed and why.

## Type

- [ ] Bug fix (behaviour parity)
- [ ] Feature
- [ ] Refactor / docs only

## Verification

- [ ] `cargo +nightly fmt --all -- --check`
- [ ] `cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings`
- [ ] `cargo +nightly test --target x86_64-unknown-linux-gnu`
- [ ] `cargo +nightly build --release --target x86_64-pc-windows-gnu`
- [ ] `cargo +nightly build --release --target i686-pc-windows-gnu`

## Parity evidence

If this changes protocol behaviour, include the wire capture or differential test result.
