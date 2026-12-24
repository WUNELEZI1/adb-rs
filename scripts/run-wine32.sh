#!/bin/sh
# 32-bit wine test runner: uses an isolated win32 prefix.
#
# Prefix selection: WINEPREFIX32 > sibling ../.wine32 > wine default.
set -e
if [ -n "${WINEPREFIX32:-}" ]; then
    export WINEPREFIX="$WINEPREFIX32"
elif [ -d "$PWD/../.wine32" ]; then
    export WINEPREFIX="$PWD/../.wine32"
fi
export WINEARCH=win32
export WINEDEBUG="${WINEDEBUG:--all}"
exec wine "$@"
