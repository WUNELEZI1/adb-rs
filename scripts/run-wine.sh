#!/bin/sh
# cargo test runner：在 Linux 开发机上用 wine 运行 64 位 Windows(gnu) 测试二进制。
#
# 用法（由 .cargo/config.toml 自动调用）：
#   cargo test --target x86_64-pc-windows-gnu
#
# prefix 取值优先级：WINEPREFIX64 > 项目同级 .wine > wine 默认。
# 刻意不读通用 WINEPREFIX，避免与 32 位 runner 互相污染。
set -e
if [ -n "${WINEPREFIX64:-}" ]; then
    export WINEPREFIX="$WINEPREFIX64"
elif [ -d "$PWD/../.wine" ]; then
    export WINEPREFIX="$PWD/../.wine"
fi
export WINEDEBUG="${WINEDEBUG:--all}"
exec wine "$@"
