#!/bin/sh
# 32 位 wine 测试 runner：使用独立的 win32 prefix。
#
# prefix 取值优先级：WINEPREFIX32 > 项目同级 .wine32 > wine 默认。
set -e
if [ -n "${WINEPREFIX32:-}" ]; then
    export WINEPREFIX="$WINEPREFIX32"
elif [ -d "$PWD/../.wine32" ]; then
    export WINEPREFIX="$PWD/../.wine32"
fi
export WINEARCH=win32
export WINEDEBUG="${WINEDEBUG:--all}"
exec wine "$@"
