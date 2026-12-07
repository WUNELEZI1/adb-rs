# 低版本 Android 设备连接根因修复 — 2026-12-07

## 结论

此前 `docs/cross-version-test-2026-12-06.md` 把「Android 5.0/8.1 连不上」归因为
"模拟器 adbd 单通道限制、测试通道限制，非代码缺陷"。**该结论错误**。实测定位到
两个真实协议缺陷，修复后 Android 5.0（API 21）与 8.1（API 27）模拟器上
connect / shell / exec-out / push / pull 全部可用。

## 缺陷一：`data_check` 不是 CRC-32，而是字节和

### 现象
`adb-rs connect 127.0.0.1:5555` 握手失败：`device link closed during handshake`。
用 Python 中继记录官方 adb 与 adb-rs 的 CNXN 字节，只有官方那一份被设备接受。

### 根因
AOSP 的 24 字节头里 `data_check`（字段名历史沿用 `data_crc32`）**不是** IEEE CRC-32：
`check_data()` 用 `adb_crc32()` 校验，而后者其实是所有 payload 字节的**累加和**
（`uint32_t sum = 0; while (len--) sum += *p++;`）。

- 官方 CNXN banner（286 字节）字节和 = `0x701d`，正是 wire 上的 `data_check`。
- adb-rs 原来写入标准 CRC-32（如 `0x67a84469`），老设备校验失败即丢弃连接。

### 为何 Android 11/16 上没暴露
Android 11（API 30）起 adbd 在 CNXN 声明 `A_VERSION_SKIP_CHECKSUM`（`0x01000001`），
双方完全忽略该字段，于是错误的 CRC-32 被"容忍"，掩盖了缺陷。Android 5.0/8.1 仍是
老协议版本，会真正校验。

### 修复
`src/utils/mod.rs`：`adb_crc32()` → `adb_checksum()`，改为字节和。
`src/transport/mod.rs`：`AdbMessage::encode()` 与 `decode_message_ex()` 改用字节和。
新增回归测试 `cnxn_encode_sets_aosp_data_checksum`，锁定官方 banner 的 `0x701d`。

### 验证（Python 原始报文）
用字节和构造 adb-rs 的最小 CNXN，API 27 上 4/4 收到 `CNXN` 设备应答；
用 CRC-32 构造则 0/4 全部被关闭。

## 缺陷二：shell 无条件用 v2，未按设备 feature 回退

### 现象
缺陷一修复后，API 21 上 `connect` 成功，但 `shell` 返回空、rc=255。
中继日志显示 adb-rs 发送 `OPEN "shell,v2:echo HI"`，设备立即回 `CLSE`。

### 根因
Android 5.0 的 CNXN banner 没有 `features=`（不支持 shell_v2 / stat_v2）。
官方 adb 依据**设备声明的** features 决定是否用 v2；adb-rs 的 `shell::run()` 只看
`-x` 参数，无条件走 v2 服务，被老设备拒绝。

### 修复
- `src/client.rs`：新增 `device_has_feature(serial, feature)`。
- `src/command/shell.rs`：`run()` 改为
  `use_v2 = !opts.no_exit_code && client.device_has_feature(&serial, "shell_v2")`，
  否则回退 `shell:`（v1）。

## 端到端验证（Wine + 官方对照模拟器）

| 版本 | connect | shell | exec-out | push/pull | 说明 |
| --- | --- | --- | --- | --- | --- |
| Android 5.0 (API 21) | ✓ | ✓ | ✓ | ✓ 512 KiB md5 一致 | SYNC v1 路径，CLSE 问题已消除 |
| Android 8.1 (API 27) | ✓ | ✓ | ✓ | ✓ 256 KiB md5 一致 | 之前被误判为"单通道限制" |

`shell 'exit 7'` 在 API 21 返回 rc=0：这是 v1 shell 的正常行为（无退出码通道），
官方 adb 在同样老设备上亦如此。

## 方法论教训

此前用"独立 Python 参考实现"对比 CRC 只证明了自洽，未证明与 AOSP 一致——同
`pair-fix-2026-12-07.md` 的教训。本次直接**抓官方 adb 的 wire 字节**（Python TCP
中继）+ 对设备做单字段变异，一次定位到"字节和 vs CRC-32"。黑盒抓包 + 变异法
应成为协议对齐的首选手段。
