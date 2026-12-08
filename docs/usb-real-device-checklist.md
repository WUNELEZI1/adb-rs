# adb-rs USB 真机验证方案（2026-12-08）

## 1. 为什么需要这份方案

沙箱环境只有 Wine + Linux 模拟器，**无法验证 USB 实际收发**：

- Wine 能验证：USB 枚举路径（SetupAPI/WinUSB FFI 的调用序列）、设备对象打开、
  以及 TCP 设备上的**完整协议栈**（CNXN/AUTH/OPEN/WRTE/CLSE、shell/push/pull/
  forward/reverse/pair/sendrecv_v2/ls_v2）。
- Wine **不能**验证：WinUSB 对真实 USB 端点的 `ReadPipe`/`WritePipe` 数据流、
  ZLP（零长度包）处理、内核驱动绑定切换、usb 热插拔在真实内核事件下的行为。

TCP 与 USB 共用同一套 transport / 协议层（见 `src/transport/mod.rs`），因此协议逻辑
已由 TCP 路径充分覆盖；本方案专门覆盖**只有 Windows 真机才能测的 WinUSB 后端**。

## 2. 环境与前置条件

| 项 | 要求 |
| --- | --- |
| 主机 OS | Windows 10 21H2+ 或 Windows 11（32/64 位各测一次） |
| 设备 | 真机 Android 手机（USB 调试已开启），建议覆盖 Android 8 / 11 / 14 至少三档 |
| USB 模式 | 首次用「仅充电」以外模式（MTP 或文件传输均可，关键看 adb 接口是否暴露） |
| 驱动 | 设备 ADB 接口绑定 WinUSB（`Zadig` 可查），或 Google USB Driver |
| 授权 | 已在设备上点过「允许 USB 调试」（RSA 密钥授权） |
| 端口 | 5037 未被官方 adb 占用（`adb kill-server` 后验证） |
| 构建产物 | `target/x86_64-pc-windows-gnu/release/adb-rs.exe` 与 `i686-pc-windows-gnu/release/adb-rs.exe` |

## 3. 验证矩阵

每项给出命令、预期输出、失败判据。所有命令在 Windows `cmd.exe` 或 PowerShell 下执行。

### 3.1 枚举路径

```cmd
adb-rs.exe usb-test
```

- **预期**：`found N ADB USB device(s)`，`trying each until one handshakes`，
  最终 `connected: <设备信息>` 与握手成功。
- **失败判据**：`no ADB USB devices found after retries` —— 枚举失败。
  - 若设备已连接：检查 WinUSB 驱动绑定（Zadig 里 ADB 接口应为 WinUSB/libusbK，
    不能是 `usbccgp` 以外的厂商驱动）；检查 `SetupDiGetClassDevsW` 的 GUID 过滤。
  - 32 位 exe 在 64 位系统上枚举为空：检查 Wow64 注册表/设备接口重定向。

### 3.2 设备识别（`devices -l`）

```cmd
adb-rs.exe devices -l
```

- **预期**：列出真机序列号，且 `product:` / `model:` / `device:` 字段取自 CNXN banner，
  与官方 `adb devices -l` 逐字段一致。
- **失败判据**：`offline` / `unauthorized` / 缺字段 —— 见 3.5 认证。

### 3.3 基础命令（USB 链路）

```cmd
adb-rs.exe -s <serial> shell "getprop ro.build.version.release"
adb-rs.exe -s <serial> shell "echo USB_OK"
adb-rs.exe -s <serial> get-state
```

- **预期**：输出设备 Android 版本、`USB_OK`、`device`；shell 正常退出不挂死。
- **失败判据**：命令无输出/超时 —— 检查 WRTE→OKAY 帧流；shell 挂死通常是因为
  设备→客户端方向未发 FIN（本实现已显式 `shutdown(Write)`）。

### 3.4 大文件双向传输（ZLP / 管道边界）

```cmd
rem 造 128 MiB 测试数据
adb-rs.exe -s <serial> shell "dd if=/dev/zero of=/data/local/tmp/usb.bin bs=1M count=128"

adb-rs.exe -s <serial> push usb.bin /data/local/tmp/usb.bin
adb-rs.exe -s <serial> pull /data/local/tmp/usb.bin usb_back.bin
certutil -hashfile usb.bin MD5
certutil -hashfile usb_back.bin MD5
```

- **预期**：两个 MD5 一致；push/pull 无 `WinUsb_ReadPipe` 错误。
- **失败判据**：
  - MD5 不一致：检查批量传输边界与 ZLP（128 MiB 是 512 字节整数倍，可触发 ZLP）。
  - `ERROR_SEM_TIMEOUT` / `ERROR_GEN_FAILURE`：WinUSB 管道策略或端点 stall，
    需要 `WinUsb_ResetPipe` / `WinUsb_AbortPipe` 恢复。
  - 传输在 4 GiB/2 GiB 边界出错：检查长度字段 u32 截断（协议限制 maxdata 1 MiB）。

### 3.5 认证路径

```cmd
rem 删除已授权后重连，验证首次授权
adb-rs.exe kill-server
adb-rs.exe -s <serial> shell "echo hi"
```

- **预期**：首次连接触发 RSA 公钥交换，设备弹出授权框；确认后可通信。
- **失败判据**：`unauthorized` 且不弹框 —— 检查 `AuthKey::load_or_generate`
  是否正确写入 `%USERPROFILE%\.android\adbkey(.pub)`；检查签名算法（SHA1+RSA PKCS#1 v1.5）。

### 3.6 热插拔

```cmd
adb-rs.exe devices -l
rem 拔掉 USB 线，等待 2 秒
adb-rs.exe devices -l
rem 重新插入，等待 2 秒
adb-rs.exe devices -l
```

- **预期**：拔掉后设备消失（`offline` 或列表为空）；重插后重新出现并可通信。
- **失败判据**：设备状态不更新 —— 检查热插拔监控线程
  （`DeviceManager::start_monitor`）在真实 WM_DEVICECHANGE / SetupAPI 事件下的行为。

### 3.7 32 位与 64 位对比

分别用 `i686` 与 `x86_64` 的 exe 跑 3.1–3.6 全部用例。

- **预期**：两者行为一致（枚举、认证、传输 MD5、退出码）。
- **失败判据**：任一用例在某一架构失败 —— 检查 FFI 结构体的指针对齐
  （`src/winapi.rs` 已有编译期 `layout` 断言，重点确认 32 位下的 `HANDLE` / `ULONG_PTR` 宽度）。

### 3.8 与官方 adb 交叉验证

同一台真机、同一 USB 口，交替运行官方 adb 与 adb-rs（都占 5037，必须 `kill-server` 交替）：

```cmd
adb kill-server & adb -s <serial> shell "getprop ro.product.model"
adb-rs.exe kill-server & adb-rs.exe -s <serial> shell "getprop ro.product.model"
```

- **预期**：输出逐字节一致。
- **注意**：官方 adb 客户端不能直连 adb-rs server（`host:version` 绑定策略），
  必须各自用自己的 client。

## 4. 已由 Wine/TCP 覆盖、无需在真机重复验证的部分

| 能力 | 覆盖方式 |
| --- | --- |
| CNXN/AUTH/OPEN/WRTE/CLSE 帧解析 | TCP 设备 + 抓帧代理逐字节比对 |
| `data_check` 字节和语义（老设备修复） | API 21/27 真机 adbd 实测 |
| shell v1/v2 门控、退出码 | API 21/30/36 差分矩阵 |
| `ls_v2`（LIS2/DNT2）、`sendrecv_v2`、`stat_v2` | API 36 差分与 pull 递归验证 |
| forward / reverse / mdns / pair | TCP 设备差分与端到端脚本 |
| `backup`/`restore` 服务串 | 抓帧代理逐字节比对官方 |

## 5. 结果记录建议

每项验证后记录：设备型号 / Android 版本 / exe 架构 / 命令 / 实际输出 / 通过与否。
若发现问题，附 `ADB_RS_SERVER_LOG` 指定的日志文件与 `WINEDEBUG` 无关的真机日志。

## 6. 已知限制（真机验证前需知）

- `-z/-Z` 压缩传输未实现（保持低依赖），flags 固定 0，不影响正确性。
- `ls -l` 的 `total` 行按字节折算（SYNC v1 无 `st_blocks`），数值与官方不同。
- `backup`/`restore` 需设备 GUI 确认，自动化环境会超时（设计行为，10 秒超时）。
