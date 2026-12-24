#!/bin/sh
# cargo test runner: run 64-bit Windows (gnu) test binaries under wine on Linux.
#
# Used automatically by .cargo/config.toml:
#   cargo test --target x86_64-pc-windows-gnu
#
# Prefix selection: WINEPREFIX64 > sibling ../.wine > wine default.
# The generic WINEPREFIX is intentionally ignored so 32-bit runs stay isolated.
set -e
if [ -n "${WINEPREFIX64:-}" ]; then
    export WINEPREFIX="$WINEPREFIX64"
elif [ -d "$PWD/../.wine" ]; then
    export WINEPREFIX="$PWD/../.wine"
fi
export WINEDEBUG="${WINEDEBUG:--all}"
exec wine "$@"
