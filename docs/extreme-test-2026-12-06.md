# 极端用例对照报告（2026-12-06）

## 1. 环境与方法

| 项 | 值 |
| --- | --- |
| 设备 | Android 11（API 30）模拟器 `adbtest`，`aosp_atd/x86_64`，TCG 软件模拟，headless |
| 官方 | `platform-tools/adb` 1.0.41 / 37.0.3-16887417，Linux 原生 |
| adb-rs | `x86_64-pc-windows-gnu` release exe，Wine 下运行（`/tmp/rs` 包装避免管道挂死） |
| 串号 | 官方 `emulator-5554`；adb-rs 不自动发现 TCP 设备，需 `connect 127.0.0.1:5555`，串号为 `127.0.0.1:5555` |
| 脚本 | `scripts/extreme2.py`，可用 `--runners official|rs --cases ...` 复跑 |
| 原始数据 | `docs/extreme2-results/{official,rs}.json` |

为避免两套 server 争用 5037 导致设备枚举互相干扰，**两端分别冷启动模拟器后单独跑完整套件**，
所有设备命令都用 `-s <serial>` 显式指定设备。每轮开始清理 server，adb-rs 额外执行
`connect 127.0.0.1:5555` 并等待设备在线。

## 2. 用例与结果

| 用例 | 内容 | 官方 | adb-rs |
| --- | --- | --- | --- |
| `big` | 128 MiB 随机文件 push + pull，md5 往返 | 通过（22.96 s / 4.45 s） | 通过（3.69 s / 1.92 s） |
| `small` | 5000 个小文件、25 层子目录 push + pull，逐文件 md5 | 通过（181.04 s / 77.25 s） | 通过（62.86 s / 55.20 s） |
| `weird` | 15 个特殊字符文件名（空格、引号、中文、emoji、换行、Tab、200 字符等） | 15/15 通过 | **失败**：push 报 `Path not found`，仅拉回 2 个文件 |
| `deep` | 40 层深目录写入并 pull | 通过 | 通过 |
| `concurrent` | 50 并发 shell + 20 并发 push + 20 并发 pull | 50/20/20 通过 | 50/20/20 通过 |
| `fuzz` | 13 项非法 forward/reverse/install/push/pull/emu/shell 输入 | 全部给出预期错误 | 3 项有差异（见第 3 节，2 项已修） |
| `stream` | 10 MiB shell 输出 + 8 MiB `exec-out` 二进制流 + 中途杀客户端后恢复 | 通过，md5 一致 | 通过，md5 一致 |
| `symlink` | 符号链接 pull、只读分区 push、空目录 push | 行为一致（均跳过符号链接） | 行为一致，但缺少 `skipping special file` 警告 |

两端在 `big` / `small` 往返的 md5 都与源文件一致；`stream` 的 shell 与 exec-out md5
也完全一致（`f1c9645d…`、`96995b58…`）。

## 3. 差异归因

### 3.1 平台限制，不是 adb-rs 逻辑缺陷

- **特殊字符文件名**：失败项恰好是 Win32 文件名禁用的 `" * ? | \n \t`，以及被当作路径分隔符的
  `\`。逐个文件复测：空格、单引号、`$`、分号、中文、emoji、前导 `-`、200 字符名全部通过；
  只有上述 Win32 非法名失败。官方 adb 跑在 Linux 原生文件系统上才能创建它们，在 Windows 上同样不行。
- **50000 字符 shell 参数**：阈值在 32767 字符附近，正是 Windows `CreateProcess` 命令行上限；
  32000 字符正常，50000 字符失败。属于平台限制。
- **adb-rs 不自动发现 TCP 设备**：与 USB 设备发现路径不同，必须显式 `connect`。测试脚本已处理。

### 3.2 真实缺陷，已修复（commit `e5237ae`）

1. `forward tcp:abc tcp:1` / `tcp:99999 tcp:1`：server 解析失败时直接断连，客户端报
   `adb server closed the connection unexpectedly ... failed to fill whole buffer`。
   现在正确回 `FAIL`，客户端显示 `Error: adb: invalid local port: invalid digit found in string`。
2. `forward tcp:0 tcp:0`：原实现接受并在后台建立转发，返回 `0`；官方拒绝。
   现在建立转发前校验远端端口，返回 `Invalid destination port: '0'`。

修复后已重新构建 exe 并重跑 `fuzz` 与完整套件，两项均通过。

### 3.3 仍存在的措辞/细节差异（未修，不影响功能）

| 场景 | 官方 | adb-rs |
| --- | --- | --- |
| `reverse tcp:abc tcp:1` | `Invalid source port: 'abc'` | `cannot bind listener: listening on specified hostname currently unsupported` |
| `pull /does/not/exist` | `failed to stat remote object ...` | `sync STA2 failed: ... errno 2` |
| `uninstall` 不存在的包 | 一行 `Failure [...]` | 同一错误输出两遍（设备输出 + 客户端包装） |
| pull 符号链接 | `warning: skipping special file ...` | 静默跳过，行为一致 |

均属于错误文案层面，退出码与行为一致。

## 4. 性能观察

本次冷启动条件下 adb-rs 在两项大数据用例上都快于官方：

| 用例 | 官方 push / pull | adb-rs push / pull |
| --- | --- | --- |
| 128 MiB | 22.96 s / 4.45 s | 3.69 s / 1.92 s |
| 5000 小文件 | 181.04 s / 77.25 s | 62.86 s / 55.20 s |

这与早期 5 MiB 对照中「pull 约为官方 1/4」的结论相反。可能原因：本次走 `sendrecv_v2`
的 1 MiB 批量写、两端分别冷启动导致缓存状态不同、TCG 软件模拟噪声较大。
**不宜据此做性能结论**，需要同一次启动内交替多轮取中位数才能定论。

## 5. 复现方式

```bash
# 先启动模拟器（TCG，headless）
export ANDROID_I_WANT_MY_TCG=yes ANDROID_SDK_ROOT=/workspace/android-sdk
emulator -avd adbtest -no-window -no-audio -no-boot-anim -no-snapshot -accel off -gpu swiftshader_indirect

# 官方基准（单独一轮）
cd /workspace/adb-rs
python3 scripts/extreme2.py --runners official

# 重启模拟器后跑 adb-rs（脚本会自动 connect 127.0.0.1:5555）
python3 scripts/extreme2.py --runners rs
```

注意：不要在两轮之间只切 server，必须重启模拟器，否则 adbd 的 TCP 连接状态会导致
设备枚举失败；模糊用例中也不要加入 `connect 127.0.0.1:1`，它会让 adbd 挂起。
