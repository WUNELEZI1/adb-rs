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
| 并发原语（有界通道 / oneshot / Notify / 双向管道） | **自研**：`src/rt.rs`（`Mutex + Condvar`，约 260 行，替代 tokio） |
| **密码学**（RSA/SHA1/PKCS#1/PKCS#8） | 使用成熟 crate（`rsa`/`sha1`/`pkcs1`/`pkcs8`/`crypto-bigint`/`rand`） |

## 命令

```
adb-rs devices [-l]                     列出设备（-l 含 product/model/transport_id）
adb-rs get-state / get-serialno / get-devpath
                                        查询设备状态 / 串号 / 传输路径
adb-rs start-server                     确保 server 在运行
adb-rs shell [cmd...]                   交互式 shell 或单条命令（支持 shell v2）
adb-rs push <local> <remote>            推送文件/目录
adb-rs pull <remote> <local>            拉取文件/目录
adb-rs install [-rdsg] [--instant] <apk>
                                        安装 APK（-r 覆盖、-d 降级、-g 授权）
adb-rs install-multiple <apk>...        分包安装（split APK）
adb-rs uninstall [-k] <pkg>             卸载应用
adb-rs bugreport [path]                 生成诊断包并拉回本地
adb-rs sync [-l] [partition...]         同步 $ANDROID_PRODUCT_OUT 到设备
adb-rs logcat / screencap / ls / jdwp   常用设备服务
adb-rs forward / reverse                端口转发
adb-rs usb / reconnect / attach / detach
                                        传输方式切换与重连
adb-rs remount / disable-verity / enable-verity
                                        系统分区读写与 verity
adb-rs keygen <file>                    生成 ADB 密钥对
adb-rs mdns check|services              无线调试的服务发现
adb-rs sideload <zip>                   sideload OTA 包（设备需在 sideload 模式）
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
| `src/rt.rs` | 自研并发原语：有界 mpsc、oneshot、Notify、双向内存管道（替代 tokio） |
| `src/i18n.rs` | CLI 输出国际化 |

## 并发模型

全仓为**同步阻塞**实现，无异步运行时：

- 每个设备连接一个 actor 线程；设备字节、控制命令、流写入合并为**单一事件队列**
  （替代 `select!`），`src/rt.rs` 提供有界通道 / oneshot / Notify / 双向管道。
- server 为 thread-per-connection；accept 用非阻塞 + 50ms 轮询以响应 `kill-server`。
- 端口转发（forward）用 `stop` 标志 + 轮询退出，替代线程无法 `abort` 的限制。

## 与官方 adb 的真机对照

在 Android 11（API 30）模拟器的**真实 adbd** 上，把官方 adb 与 Wine 下的 adb-rs
接入同一 TCP 代理逐帧比对，12 项操作（devices / shell / 退出码 / push / pull /
ls / screencap / forward / reverse / logcat …）输出与哈希完全一致，
1 MiB 传输与 PNG 截图的 md5 相同。

对照过程修掉 6 类真实协议缺陷（`A_VERSION_SKIP_CHECKSUM` 校验和语义、banner 缺
`features=`、SYNC v1 的 STAT/DENT/DONE 尺寸、转发结束不发 FIN、`reverse:` 服务名、
`host-serial:` 解析）。完整记录见 [`docs/compare-with-official-adb.md`](docs/compare-with-official-adb.md)。

## 已知限制

- server 默认监听 `127.0.0.1:5037`，与 Google adb 互斥；若端口被占用，请先 `adb kill-server`。
- 文件传输在设备支持时使用 `sendrecv_v2`（>64 KiB 的文件）与 `stat_v2`；
  `ls`/目录列举在设备声明 `ls_v2` 时走 `LIS2`（DNT2 自带 size/mtime，省掉逐条目
  `STAT`），否则回退 SYNC v1 `LIST`。
- `-z/-Z`（brotli/lz4/zstd 压缩）尚未实现：v2 的 flags 固定为 0（不压缩），
  这是为保持低依赖、仅 6 个纯 Rust 密码学依赖的有意取舍。
- `pull` 大文件吞吐：server 转发与本地写入已做批量聚合优化，64 MiB 实测
  从约 2.0–2.35 s 降到 0.91–1.13 s（约 2.2 倍，~70 MB/s）；push 此前已基本持平官方。
- `backup`/`restore` 已补齐命令与服务串（抓帧确认与官方逐字节一致），但因
  Android 12+ 已废弃该能力、且需设备 GUI 确认，自动化环境会 10 秒超时。
- `pair`（Android 11 无线调试配对）已完整实现并端到端验证通过（TLS 1.3 +
  SPAKE2 + AES-128-GCM，均自研）。根因是 TLS exporter label：AOSP/BoringSSL
  用的是带结尾 NUL 的 `"adb-label\0"`（`sizeof=10`），原实现用了空 label，
  导致双方导出密钥不同、AES-GCM 解密失败。修复后可一次配对成功，且配对后
  免授权 `connect` + `shell` 正常。详见 `docs/pair-fix-2026-12-07.md`。
- `ls -l` 的 `total` 行按字节折算，官方取 `st_blocks`，数值不同（SYNC v1 无块数字段）。
- USB 实际收发仍需 Windows 真机；Wine 只能验证到枚举路径与 TCP 设备的完整流程
  （TCP 与 USB 共用同一套 transport / 协议层）。

## License

MIT License. 见 `LICENSE`。
