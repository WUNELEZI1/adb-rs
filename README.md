# adb-rs

一个纯 Rust 实现的 ADB（Android Debug Bridge）客户端与 server，**不依赖 `adb.exe`**。

- **仅 Windows（32/64 位）**：USB 传输走系统自带的 WinUSB，通过 `src/winapi.rs` 自行声明
  的 `extern "system"` 绑定调用（无 `libusb`、无 `AdbWinApi.dll`、无 `windows-sys`）。
- **协议对齐 AOSP**：24 字节消息头（command/arg0/arg1/data_length/data_crc32/magic）、
  CNXN/AUTH/OPEN/OKAY/FAIL/WRTE/CLSE/SYNC、SYNC 文件传输（LIST/SEND/RECV/STAT）均按
  `docs/dev/protocol.md` 实现；USB 整包长度时显式补 ZLP。
- **认证**：PKCS#8 / PKCS#1 PEM 与旧版 hex 私钥；RSA-SHA1 签名。
- **CLI 国际化**：默认 en-US，支持 zh-CN / fr / ru / es / ar（`--language` / `ADB_LANG` / `LANG`）。

## 自研范围

| 能力 | 实现 |
| --- | --- |
| USB 枚举与收发 | **自研**：SetupAPI + WinUSB FFI（`src/winapi.rs`，含 x86/x64 布局断言） |
| CLI 解析 | **自研**：手写解析器（24 个子命令、全局选项、shell 参数透传） |
| 错误层 | **自研**：`src/error.rs`（`Result`/`Context`/`bail!`） |
| 日志 | **自研**：`src/log.rs`（四档宏，stderr 输出） |
| hex 编解码 | **自研**：`src/utils/hex.rs` |
| 协议 / 传输 / server | 本仓库源码 |
| **密码学**（RSA/SHA1/PKCS#1/PKCS#8） | 使用成熟 crate（`rsa`/`sha1`/`pkcs1`/`pkcs8`/`crypto-bigint`/`rand`） |
| 异步运行时 | `tokio`（**待替换**，见「已知限制」） |

## 命令

```
adb-rs devices                          列出设备
adb-rs shell [cmd...]                   交互式 shell 或单条命令（支持 shell v2）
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

## 构建与验证

工具链与依赖全部固化在 `/workspace`：

```bash
export RUSTUP_HOME=/workspace/.rustup CARGO_HOME=/workspace/.cargo

# 交付目标（Windows）
cargo +nightly build --release --target x86_64-pc-windows-msvc
cargo +nightly build --release --target i686-pc-windows-msvc

# 质量门禁
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings
cargo +nightly test  --target x86_64-unknown-linux-gnu    # 纯协议/CLI 逻辑
cargo +nightly test  --target x86_64-pc-windows-gnu       # 含 WinUSB FFI（wine 执行）
cargo +nightly test  --target i686-pc-windows-gnu
```

- **国内源**：`$CARGO_HOME/config.toml` 已指向 `rsproxy.cn`。
- **依赖固化**：`cargo vendor` 到 `vendor/`，项目 `.cargo/config.toml` 指向
  `vendored-sources`，可完全离线构建（`--offline` 已验证）。
- **wine**：`.cargo/config.toml` 为 `*-windows-gnu` 配置了 runner，
  Windows 专用代码（含自写 FFI）可直接在 Linux 上 `cargo test`。

## 架构

| 模块 | 职责 |
| --- | --- |
| `src/winapi.rs` | 自写 Win32 FFI：SetupAPI / WinUSB / kernel32（24 个函数） |
| `src/transport/` | ADB 消息帧、splitter、连接 actor；`usb_transport.rs` 为 WinUSB 后端 |
| `src/protocol/` | host / sync / shell(v2) / push / pull / exec 的线格式编解码 |
| `src/auth/` | RSA 密钥生成/持久化、AUTH token 签名、mincrypt 公钥格式 |
| `src/server/` | 本地 server（TCP 5037）：packet / parser / dispatcher / listener |
| `src/client.rs` | client：自动拉起 server 并转发 host/device 服务 |
| `src/command/` | 各 CLI 子命令实现 |
| `src/error.rs` / `src/log.rs` / `src/utils/hex.rs` | 自研错误层 / 日志 / hex |
| `src/i18n.rs` | CLI 输出国际化 |

## 已知限制

- **异步运行时仍是 `tokio`**：全仓 401 处 `.await`、8 处 `select!`、19 处 `spawn`，
  同步化是一次独立的大重构（涉及 actor、server 并发、`duplex` 内存流、超时语义），
  尚未完成。其余依赖均已自研或属于允许的密码学范畴。
- server 默认监听 `127.0.0.1:5037`，与 Google adb 互斥；若端口被占用，请先 `adb kill-server`。
- 无 Windows 真机时只能用 wine 验证到「可运行 + 枚举路径不崩」，USB 实际收发需真机。
