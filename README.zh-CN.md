# adb-rs

**纯 Rust 实现的自包含 ADB 客户端与 server —— 不依赖 `adb.exe`、不加载额外 DLL、无异步运行时。**

[![CI](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#环境要求)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-8%20crypto%20%2B%20fs-toolkit-blue.svg)](#依赖)

**语言：** [English](README.md) · 简体中文 · [Русский](README.ru.md)

---

## 为什么选择 adb-rs

`adb-rs` 自己实现 ADB 线协议，不调用 Google 的 `adb.exe`，也不链接 `AdbWinApi.dll` 或
`libusb`。产物是约 1 MB 的单文件可执行程序，依赖已 vendor，可完全离线构建。

它面向需要与官方工具**行为完全一致**的场景——通过逐帧抓包验证，而不是"看起来差不多"：

- **线级协议对齐**：24 字节消息头、CNXN/AUTH/OPEN/OKAY/FAIL/WRTE/CLSE、
  `A_VERSION_SKIP_CHECKSUM`，以及老版本 adbd 使用的 AOSP **字节和** `data_check`（不是 CRC-32）。
- **按特性协商，而非假设**：只有设备声明 `shell_v2` / `stat_v2` / `sendrecv_v2` / `ls_v2`
  时才使用，Android 5.0 自动回退 v1 服务。
- **无线调试配对**：完整实现 `pair`：TLS 1.3 + SPAKE2（edwards25519）+ AES-128-GCM，
  包括 BoringSSL 的 `"adb-label\0"` exporter label（多数重实现会在这里出错）。

## 功能

| 领域 | 能力 |
| --- | --- |
| 传输 | USB：Windows 原生 WinUSB / `androidusb.sys`，Linux/macOS 使用 `nusb`（usbfs/IOKit）；以及 TCP 上的 ADB |
| 协议 | CNXN/AUTH/OPEN/WRTE/OKAY/CLSE/FAIL、host 服务、forward 与 reverse；`A_STLS` TLS 1.3 无线调试传输与自动重连 |
| 文件传输 | SYNC v1/v2（`sendrecv_v2`、`stat_v2`、`-z lz4` 压缩）、递归 push/pull、符号链接、`--sync`、`-n` 干跑、`-a` |
| Shell | `shell_v2`（stdout/stderr 分离 + 退出码）、PTY、stdin 转发 |
| 配对 | Android 11+ `pair`（TLS 1.3 + SPAKE2 + AES-128-GCM）；配对后的密钥可直接用于无线 TLS `connect` |
| 发现 | `mdns check` / `mdns services`（mDNS PTR/SRV/A） |
| 国际化 | 默认英文；`--language` / `ADB_LANG` 支持 zh-CN、fr、ru、es、ar |
| 其他 | `backup`/`restore`、`install-multiple`、APEX 流式安装、`bugreport`、`sideload`、`keygen`、`emu`、`server-status`、`track-devices`/`track-app` protobuf |

## 快速开始

```bat
:: 列出设备（USB 与 TCP）
adb-rs.exe devices -l

:: shell、推送、拉取
adb-rs.exe -s <serial> shell "getprop ro.build.version.release"
adb-rs.exe -s <serial> push .\app.apk /data/local/tmp/app.apk
adb-rs.exe -s <serial> pull /data/local/tmp/log.txt .\log.txt

:: 无线调试：先配对，再连接
adb-rs.exe pair 192.168.1.42:37123
adb-rs.exe connect 192.168.1.42:5555
```

## 命令

```
devices [-l]                列出设备（-l 含 product/model/device/transport_id）
connect <host:port>         连接 TCP 设备
disconnect [host:port]      断开指定或全部 TCP 设备
shell [cmd...]              交互式 shell 或单条命令（shell v2）
push [-n] [--sync] [-z lz4] <local> <remote>  推送文件、目录或符号链接
pull <remote> <local>       拉取文件或目录
install [-rdsg] [--instant] <apk|apex>
install-multiple <apk>...   分包安装（split APK）
uninstall [-k] <pkg>
bugreport [path]            生成诊断包并拉回
sync [-l] [partition...]    同步 $ANDROID_PRODUCT_OUT 分区
logcat / screencap / ls / jdwp
forward / reverse           端口转发（list/remove/remove-all）
usb / reconnect / attach / detach
remount / disable-verity / enable-verity
keygen <file>               生成 ADB 密钥对
mdns check|services         无线调试服务发现
pair <host:port> [code]     无线调试配对
sideload <zip>
root / unroot / reboot [mode] / tcpip <port>
emu <cmd>                   模拟器控制台
wait-for-device [kind]      等待设备上线（device|usb|local）
backup / restore            旧版应用数据备份（Android 12+ 已废弃）
start-server / kill-server
```

运行 `adb-rs.exe --help` 查看当前语言的完整帮助。

## 架构

```
+-----------+      host 协议 (5037)      +-------------+      ADB 协议      +--------+
|  adb-rs   | <-----------------------> | adb-rs      | <---------------> | adbd   |
|  client   |                            | server      |   USB / TCP       | 设备   |
+-----------+                            +-------------+                   +--------+
                                                |
                                     每设备一个 transport actor
                                     （单事件队列，同步运行时）
```

- `src/cli.rs` —— 手写参数解析器与 `Commands` 枚举（不依赖 clap）。
- `src/command/` —— 每个子命令族一个模块（`push`/`pull`/`ls`、`install`/`uninstall`、
  `shell`、`sync`、`backup`/`restore`、host 查询等）。
- `src/runtime.rs` —— 约 260 行同步运行时（`Mutex + Condvar`）：有界 mpsc、oneshot、`Notify`、
  双向管道，完全替代 tokio。
- `src/winapi.rs` —— 手写 Win32 FFI，含 x86/x64 编译期布局断言。
- `src/transport/` —— ADB 分帧、握手、特性协商、流多路复用。
- `src/server/` —— host 服务分发、forward/reverse、`host-serial:` 解析。
- `src/protocol/` —— SYNC v1/v2、shell v2 帧、push/pull、exec。
- `src/pair/` —— TLS 1.3、SPAKE2、X.509、配对包编解码。

## 与 AOSP adb 的兼容性

所有差异都是通过抓取官方 adb 的线上字节并回放定位的，而不是靠猜测。要点：

- `data_check` 是**字节累加和**，不是 CRC-32。老版本 adbd（API < 30）会校验它；
  用 CRC-32 会导致握手静默失败。已修复并由回归测试锁定。
- 设备未声明 `shell_v2` 时，`shell,v2:` 会被 `CLSE` 拒绝；现在会协商回退到 `shell:`。
- `ls_v2` 使用 `LIS2`/`DNT2`，定长头是 **72 字节**（不是 68）。
- `backup`/`restore` 的服务串是 `backup: '-all' '-apk'` 与 `restore:`（不是 base64）。
- 文件传输哈希与官方一致。

已在 API 21/27/30/36 模拟器和真实 adbd 上对照：63 项命令矩阵一致，文件哈希一致，
`ls` 输出逐字节相同。

## 环境要求

- Windows 10/11（x86/x64）、Linux 或 macOS。
- Windows：ADB 接口需绑定 WinUSB（开启 USB 调试后通常如此），保留原生高速通道。
- Linux：需要 `/dev/bus/usb` 访问权限（例如 udev 规则 `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`）；macOS 无需额外 USB 权限配置。
- Windows 除系统库外无运行时 DLL 依赖；Linux/macOS 通过 vendored 纯 Rust `nusb` 访问 USB。

## 构建

```bash
# 离线构建；依赖已 vendor
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# 正式发布（MSVC，无需 MinGW 工具链）
cargo +nightly build --release --target x86_64-pc-windows-msvc --offline
cargo +nightly build --release --target i686-pc-windows-msvc  --offline

# Linux / macOS（nusb USB 后端）
cargo +nightly build --release --offline

# GNU 目标，仅用于在 Linux 下通过 wine 跑测试
cargo +nightly build --release --target x86_64-pc-windows-gnu --offline
cargo +nightly build --release --target i686-pc-windows-gnu  --offline
```

### 依赖

8 个纯 Rust 密码学 crate（`rsa`、`pkcs1`、`pkcs8`、`crypto-bigint`、`sha1`、`sha2`、
`curve25519-dalek`、`rand`）——无 C 工具链、无 OpenSSL、无异步运行时——以及用于 LZ4 流式压缩的
同级共享 [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs)。HMAC-SHA256、
HKDF-SHA256 与 AES-128-GCM 基于 `sha2` 在仓库内实现（`src/crypto`）。其余全部（CLI 解析、错误层、日志、
hex、FFI、通道、ADB 协议）在本仓库内实现。

## 测试

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 134 个用例（116 单测 + 11 端到端 + 7 新特性）
```

`tests/e2e.rs` 用编译出的真实二进制驱动 `scripts/fake-adbd.py`——一个实现 CNXN、`sync:`（v1/v2、LZ4、ls_v2）
和极简 shell 的 Python 测试桩——无需真机即可覆盖 push/pull/ls/shell 以及 `install-multiple`。每个用例
拥有独立的假设备与独立的 daemon 端口（`ANDROID_ADB_SERVER_PORT`，与 AOSP adb 同名覆盖项），没有
Python 时自动跳过。该测试桩也可手工使用：

```bash
python3 scripts/fake-adbd.py --port 0 --root /tmp/fake-root --verbose
ANDROID_ADB_SERVER_PORT=15037 adb-rs connect 127.0.0.1:<打印出的端口>
```

`scripts/vusb/run_matrix.py` 提供 Wine 虚拟 USB 矩阵（常规设备、杂牌/非常规端点、IN/OUT 非对称包长、
CDC-ACM 串口拒绝、AUTH 已知密钥/首次授权、TCP 对照），同时跑 adb-rs 与官方 adb。

CI（`.github/workflows/ci.yml`）包含：Linux 格式/静态检查/单测/假设备 e2e（`check`）、
Windows 原生单测（`windows-test`）、Windows x64/x86 构建，以及真实 Android 模拟器的端到端
任务（`emulator-e2e`，API 21 与 API 36）：`scripts/emulator-e2e.sh` 通过
`connect 127.0.0.1:<port>` 驱动模拟器 adbd，验证 push/pull（v1/v2/LZ4）、ls 与 shell。
tag 触发的发布仍由 `release.yml` 负责，只做构建与发布。

## 已知限制

- 压缩**仅支持 LZ4**（`push`/`pull -z lz4`）。Brotli 与 Zstandard 会显式报错，而不是静默退回
  未压缩传输。编解码器为纯 Rust 自研，未新增依赖：16 MiB 混合负载实测压缩 555 MB/s、
  解压 675 MB/s，瓶颈仍在 USB 链路。
- `adb ls -l` 的 `total` 行按字节折算；SYNC v1 不提供 `st_blocks`。
- `backup`/`restore` 为命令对齐而保留，但 Android 12+ 已废弃且需要设备 GUI 确认（10 秒超时）。
- Windows USB 使用原生 WinUSB 后端，已在 Wine 下通过 WinUSB/SetupAPI 垫片 + 虚拟设备验证（`scripts/vusb/`）；发布前仍建议在实体 Windows 主机上用真机复核。Linux/macOS USB 使用 `nusb`，已在 CI 对两个目标做编译/类型检查，仍建议各自实机验证。
- adb-rs 与官方 adb 都占用 `127.0.0.1:5037`，请交替运行。

## 许可证

MIT —— 见 [LICENSE](LICENSE)。
