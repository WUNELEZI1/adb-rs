# adb-rs

一个纯 Rust 实现的 ADB（Android Debug Bridge）客户端与 server，**不依赖 `adb.exe`**。

- **跨平台**：Windows / Linux / macOS 均可编译运行。USB 后端基于 [`rusb`](https://crates.io/crates/rusb)（vendored libusb，静态编译，运行时无外部动态库）。
- **协议对齐 AOSP**：24 字节消息头（command/arg0/arg1/data_length/data_crc32/magic）、CNXN/AUTH/OPEN/OKAY/FAIL/WRTE/CLSE/SYNC、SYNC 文件传输（LIST/SEND/RECV/STAT）均按 `docs/dev/protocol.md` 实现。
- **认证**：PKCS#8 / PKCS#1 PEM 与旧版 hex 私钥；RSA-SHA1 签名；Unix 下私钥以 `0600` 落盘、目录 `0700`。
- **CLI 国际化**：默认 en-US，支持 zh-CN / fr / ru / es / ar（`--language` / `ADB_LANG` / `LANG`）。

## 命令

```
adb-rs devices                          列出设备
adb-rs shell [-s SERIAL] [cmd...]       交互式 shell 或单条命令（支持 shell v2）
adb-rs push <local> <remote>            推送文件/目录
adb-rs pull <remote> <local>            拉取文件/目录
adb-rs install <apk>                    安装 APK
adb-rs logcat / screencap / ls / jdwp   常用设备服务
adb-rs forward / reverse                端口转发
adb-rs root / unroot / reboot / tcpip   设备控制
adb-rs emu <cmd>                        模拟器控制台
adb-rs wait-for-device [kind]           等待设备上线
adb-rs connect <host:port>              连接 TCP 设备
adb-rs kill-server                      停止本地 server
adb-rs --help                           完整帮助（当前语言）
```

## 构建与验证（nightly / edition 2024）

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --all-targets -- -D warnings
cargo +nightly test
cargo +nightly build --release
```

## Linux 权限配置

普通用户需 udev 规则才能访问 USB 设备（与官方 adb 相同）：

```bash
# /etc/udev/rules.d/51-android.rules
SUBSYSTEM=="usb", ATTR{idVendor}=="18d1", MODE="0666", GROUP="plugdev"
SUBSYSTEM=="usb", ATTR{idVendor}=="0e8d", MODE="0666", GROUP="plugdev"
sudo udevadm control --reload-rules && sudo udevadm trigger
```

macOS 无需额外规则。

## 架构

| 模块 | 职责 |
| --- | --- |
| `src/transport/` | ADB 消息帧、splitter、设备连接 actor；`usb_transport.rs` 为 rusb USB 后端 |
| `src/protocol/` | host / sync / shell(v2) / push / pull / exec 的线格式编解码 |
| `src/auth/` | RSA 密钥生成/持久化、AUTH token 签名、mincrypt 公钥格式 |
| `src/server/` | 本地 server（TCP 5037）：packet / parser / dispatcher / listener |
| `src/client.rs` | client：自动拉起 server 并转发 host/device 服务 |
| `src/command/` | 各 CLI 子命令实现 |
| `src/i18n.rs` | CLI 输出国际化 |

## 已知限制

- server 默认监听 `127.0.0.1:5037`，与 Google adb 互斥；若端口被占用，请先 `adb kill-server`。
- USB 大包传输在整包长度时显式发送 ZLP（对齐 AOSP `zero_length_packet.md`）；IN/OUT 的 `wMaxPacketSize` 分别取自端点描述符。
