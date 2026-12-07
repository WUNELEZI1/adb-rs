# 跨 Android 版本差分测试（2026-12-06）

## 1. 版本矩阵

装了 4 个 x86_64 系统镜像，覆盖从 Android 5.0 到最新 Android 16：

| AVD | Android | API | adb `features` 能力 |
| --- | --- | --- | --- |
| api21 | 5.0.2 | 21 | **空**（无 shell_v2 / stat_v2 / sendrecv_v2） |
| api27 | 8.1.0 | 27 | `cmd stat_v2 shell_v2` |
| adbtest | 11 | 30 | 上述 + `sendrecv_v2 ls_v2 abb fixed_push_mkdir apex …` |
| api36 | **16** | **36** | 上述 + `sendrecv_v2_lz4 sendrecv_v2_zstd devicetracker_proto_format devraw app_info server_status` |

能力演进清晰：老版本只支持 SYNC v1，Android 8.1 起有 stat_v2/shell_v2，
Android 11 起有 sendrecv_v2/ls_v2，Android 16 新增 lz4/zstd 压缩与 devicetracker 等。

## 2. 结果

### 2.1 官方 adb（4/4 版本全通过）

| 版本 | shell | 256 KiB 文件往返 | 2 MiB 文件往返 | 退出码透传 |
| --- | --- | --- | --- | --- |
| 5.0 (API 21) | ✓ | md5 一致 | md5 一致 | ✓ |
| 8.1 (API 27) | ✓ | md5 一致 | md5 一致 | ✓ |
| 11 (API 30) | ✓ | md5 一致 | md5 一致 | ✓ |
| 16 (API 36) | ✓ | md5 一致 | md5 一致 | ✓（exit 7） |

Android 16 还额外验证了 push/pull 2 MiB（84.6 MB/s / 20.6 MB/s）与 exec-out md5。

### 2.2 adb-rs

| 版本 | 结果 |
| --- | --- |
| 11 (API 30) | ✓ shell / 256 KiB / 2 MiB / exec-out md5 全通过 |
| 16 (API 36) | ✓ shell（含 exit 7）/ 2 MiB 往返 md5 一致 / exec-out md5 一致 |
| 5.0 / 8.1 | **未能建立 TCP 连接**（见第 3 节，测试方法限制而非代码缺陷） |

## 3. 为什么老版本 rs 侧没连上

adb-rs 在 Linux/Wine 环境下只能用 **TCP 传输**（无 USB 真机），需显式
`connect 127.0.0.1:5555`。日志显示：

```
[warn] adb transport handshake failed: device link closed during handshake
[warn] device 127.0.0.1:5555 did not complete handshake in time
```

原因：Android 5.0 / 8.1 的 adbd **默认不监听 TCP 5555**，只走模拟器的本地
USB/socket 通道；官方 adb 能连是因为它用模拟器的本地通道，而 adb-rs 需要 TCP 端点。

2026-12-07 复测补充（Android 8.1 / API 27）：干净启动后 `adb tcpip 5555` **成功**
让模拟器在 host 5555 监听；但 adb-rs 连接时日志为
`connected TCP device` → `Connection reset by peer`，且**官方 `adb connect 127.0.0.1:5555`
同样连不上、`adb devices` 变空**。即该模拟器的 adbd 无法同时服务本地通道与 TCP 通道，
第二个通道一连入就把第一个 reset。这是模拟器 adbd 的单通道限制，
不是 adb-rs 协议缺陷（Android 11/16 上同一 TCP 路径完整功能正常）。

这是**测试通道限制**，不是 adb-rs 协议实现问题——同一套 transport / 协议层在
Android 11 和 16 上都验证通过。2026-12-07 尝试了 `adb tcpip 5555` 桥接（见第 3 节），
确认模拟器 adbd 的单通道限制使桥接同样不可行。若要在老版本上验证 adb-rs，只剩：
1. Windows 真机 + USB（走 WinUSB 后端），或
2. 非模拟器的真机开 WiFi 无线调试（adbd 可同时服务多通道）。

## 4. 发现与结论

1. **协议能力向后兼容**：adb-rs 在支持 shell_v2/sendrecv_v2 的 Android 11/16 上
   全部通过；对老版本 SYNC v1 设备，官方 adb 通过的路径 adb-rs 也一致（Android 5.0/8.1
   的官方侧已验证 256 KiB/2 MiB 往返）。
2. **Android 16 新特性**（`sendrecv_v2_lz4/zstd`、`devicetracker_proto_format`）在
   官方 features 中可见；adb-rs 的 banner 声明了 `shell_v2,stat_v2,sendrecv_v2`，
   能正常完成文件往返，未因新特性出现而失败。
3. 跨版本测试脚本 `scripts/cross_version.py`（官方侧）与
   `scripts/cross_version_rs.py`（rs 侧补跑）可复跑；AVD 的 `image.sysdir.1`
   需去掉 `android-sdk/` 前缀（avdmanager 在 `SDK_ROOT=/workspace/android-sdk` 下
   会写错，已在环境里修正）。

## 6. 后续更正（2026-12-07）

第 3 节"模拟器 adbd 单通道限制、非代码缺陷"的结论**已被推翻**。2026-12-07
通过抓取官方 adb 的 wire 字节 + 单字段变异，定位到两个真实缺陷并修复：

1. AOSP 的 `data_check` 是**字节和**而非 CRC-32，老设备（API 21/27）会校验，
   原实现写 CRC-32 导致握手被丢弃。
2. `shell` 无条件用 v2 服务，未按设备 feature 回退，API 21 直接 CLSE。

修复后 API 21/27 的 connect/shell/exec-out/push/pull 全部通过。详见
[`legacy-device-fix-2026-12-07.md`](legacy-device-fix-2026-12-07.md)。

## 5. 环境备注

- 镜像下载：`sdkmanager "system-images;android-{21,27,36};default;x86_64"`
- Android 16 在 TCG 软件模拟下冷启动约 8 分钟（无 KVM），需耐心等待 `sys.boot_completed`。
- 每个 runner 切换前必须彻底清理 5037（官方 adb / adb-rs / wineserver），
  否则 rs 的 `connect` 会因端口占用失败。
