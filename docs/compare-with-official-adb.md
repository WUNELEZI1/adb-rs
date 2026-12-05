# 与官方 adb 的真机协议对照

本文记录 adb-rs 与 Google adb 在同一台真实 `adbd` 上的逐项对照，以及对照中发现并修复的协议缺陷。
结论先说：**功能面已完全对齐**（12 项操作输出/哈希一致），过程中修掉 6 类真实协议 bug。

## 1. 对照环境

| 角色 | 实现 |
| --- | --- |
| 设备端 | Android 11（API 30）`aosp_atd` x86_64 模拟器，Linux 原生 KVM 不可用，改用 QEMU TCG 软件模拟（`ANDROID_I_WANT_MY_TCG=yes`） |
| 参考实现 | Google platform-tools 37.0.3（`adb` 1.0.41），Linux 原生 |
| 被测实现 | adb-rs，`x86_64-pc-windows-gnu` release，在 Wine 下运行 |
| 抓帧 | 自制 TCP 透明代理（`/tmp/tap.py`）：监听 6555 → 转发 5555，按 24 字节帧头解析 CNXN/AUTH/OPEN/OKAY/WRTE/CLSE |

两条路径都经同一代理接入同一个 `adbd`，因此差异只可能来自实现本身：

```
官方 adb  ─┐
           ├─→ 127.0.0.1:6555 (tap) ─→ 127.0.0.1:5555 (emulator adbd)
adb-rs    ─┘
```

设备上先由官方 adb 完成密钥授权，再把同一把 `~/.android/adbkey` 复制到 Wine 的用户目录，
两边使用**同一密钥**，避免认证路径差异干扰比较。

## 2. 结果对照

同一设备、同一序列、同一文件：

| 操作 | 官方 adb | adb-rs | 一致 |
| --- | --- | --- | --- |
| `devices` | `127.0.0.1:6555  device` | 同 | ✅ |
| `shell 'echo hi; uname -r'` | `hi` + 内核版本 | 同 | ✅ |
| `shell 'exit 7'` 退出码 | 7 | 7 | ✅ |
| `ls -l /data/local/tmp` | 12 个文件 | 12 个文件 | ✅（`total` 行口径不同，见 §5） |
| `push`/`pull` 42 B | md5 `dda2fbaf…` | 同 | ✅ |
| `push`/`pull` 1 MiB | md5 `a650ea2d…` | 同 | ✅ |
| `exec-out screencap -p` | 12504 B，md5 `99f9d86d…` | 同 | ✅ |
| `forward tcp:7010 jdwp:<pid>` | JDWP 握手原样回显 | 同 | ✅ |
| `forward --list` | `<serial> tcp:7010 jdwp:729` | 同格式 | ✅ |
| `reverse tcp:8010 tcp:8010` | 打印端口，`--list` 有条目 | 同 | ✅ |
| `reverse --remove-all` | 静默成功 | 同 | ✅ |
| `logcat -d -t 2` | 有输出 | 同 | ✅ |

协议帧总量（整轮）：官方 **157** 帧，adb-rs **186** 帧。差异来自 `ls`（见 §5），不是错误。

## 3. 对照中发现并修复的缺陷

每一条都是"官方能跑、我们跑不通"，靠帧级对比定位。

### 3.1 CNXN 版本与校验和（握手 100% 失败）

设备回复的 CNXN 里 `data_crc32` 字段是 `0x000062ba`，而载荷的真实 CRC32 是 `0x52fae1ff`；
换连接重试仍是同一值（不是内存垃圾）。官方 adb 发出的 CNXN/OPEN/WRTE 同样写入非 CRC 值。

原因：AOSP 定义 `A_VERSION_SKIP_CHECKSUM = 0x01000001`，设备声明 `0x1000001`，
**自此版本起该字段不再计算也不再校验**。

修复：对外声明 `0x01000001`，并按对端版本决定是否校验
（`peer_version < A_VERSION_SKIP_CHECKSUM` 时才验）。原先按老协议校验，
设备每一条 CNXN 都被判成 `corrupt frame`，握手必然失败。

### 3.2 CNXN banner 缺少 features

原 banner 是 `host::<tag>`，没有 `features=`。`adbd` 依据主机 banner 决定启用哪些服务，
未声明 `shell_v2` 就不会启用 shell v2。

修复：banner 改为 `host::features=shell_v2`；`host:features` 同步改为诚实列表
（原先虚报 `stat_v2`/`ls_v2`/`push_sync` 等未实现能力）。

### 3.3 SYNC v1 的 STAT 不是"id + 长度 + 数据"

设备对 `STAT` 的回复是 16 字节：

```
53 54 41 54 | b6 81 00 00 | 10 00 00 00 | df ba 13 6b
"STAT"        mode=0666      size=16        mtime
```

`sync_stat_v1` 是定长结构 `{id, mode, size, mtime}`，**没有长度字段**（AOSP `file_sync_protocol.h`）。
原实现按 `id+len+body` 解析，把 `mode=0x81b6` 当作 33206 字节的 body 长度，于是 `pull` 永久阻塞。

### 3.4 SYNC v1 的 DENT / DONE 尺寸各不相同

实测一条 `LIST` 回复：

```
DENT | mode | size | mtime | namelen | name      ← 20 字节定长头 + 名字
…
DONE | 00×16                                  ← DONE 也是 20 字节
```

而 `RECV` 的结束标记属于 `sync_data` 结构，只有 **8 字节**（`DONE` + 4 字节 0）。
原实现把两者都当 `id+len`，DENT 会把 `mode` 当长度、DONE 会残留 12 字节，后续帧全部错位。

修复后 `ls`/`pull` 均正常；单测里固定了这三种尺寸（`list_parses_dent_and_consumes_full_done`）。

### 3.5 server 转发结束不发 FIN（shell 输出正确但不退出）

设备侧流关闭后，代理线程只是 `drop` 掉 socket —— 但另一线程还持有同一 socket 的克隆，
内核不会发出 FIN，客户端永远等不到 EOF。

修复：设备→客户端方向结束时显式 `shutdown(Write)`。

### 3.6 reverse 的服务名与回复形态

用设备当裁判（逐条 OPEN 试探），官方实际发送：

| 操作 | 服务串 | 回复 |
| --- | --- | --- |
| 创建 | `reverse:forward:tcp:8010;tcp:8010` | `OKAY` + 4 位十六进制长度 + 端口 |
| 列表 | `reverse:list-forward` | 4 位十六进制长度 + 条目（**无 OKAY 前缀**） |
| 删除 | `reverse:killforward:tcp:8010` | 只有 4 字节 `OKAY`，随后关闭 |
| 全删 | `reverse:killforward-all` | 同上 |

原实现用了 `remove-forward:` 系列（被 `adbd` 回 `FAIL not a reverse forwarding command`），
且不消费状态行，会把 `OKAY00048000` 当业务输出打印。

### 3.7 其他一并修正

- `host-serial:<serial>:<service>` 前缀原先不被解析（只认 `host:`），官方客户端的
  `-s` 转发请求会直接 `unknown command`。
- `forward` 成功回复应为端口号（原为 `0\tforward tcp:… ;`）；`--list` 输出
  `<serial> <local> <remote>`、去表头；`--remove`/`--remove-all` 静默。
- 自动拉起的 server 曾继承父进程 stdout/stderr，导致 `adb-rs … | cat` 永不返回；
  改为 `/dev/null`（`ADB_RS_SERVER_LOG` 可落盘）。
- server 转发缓冲 8 KiB → 64 KiB：1 MiB `push` 的 WRTE 帧数从 127 降到 17，
  整轮帧数 414 → 186。

## 4. 复现方式

```bash
# 1) 模拟器（无 KVM 时用 TCG，启动约 1-2 分钟）
export ANDROID_I_WANT_MY_TCG=yes
$ANDROID_SDK/emulator/emulator -avd adbtest -no-window -no-audio -no-boot-anim -accel off &

# 2) 抓帧代理
python3 tap.py 6555 5555 &

# 3) 官方 adb
adb connect 127.0.0.1:6555
adb -s 127.0.0.1:6555 shell 'echo hi'
adb -s 127.0.0.1:6555 push big.bin /data/local/tmp/x

# 4) adb-rs（Wine）
wine adb-rs.exe connect 127.0.0.1:5555
wine adb-rs.exe -s 127.0.0.1:5555 shell 'echo hi'
wine adb-rs.exe -s 127.0.0.1:5555 push 'Z:\tmp\big.bin' /data/local/tmp/y
```

注意：官方 adb 与 adb-rs 的 server 都占用 `127.0.0.1:5037`，必须交替运行
（`adb kill-server` / 结束 `adb-rs.exe server`）。

## 5. 仍存在的差异（已知、非缺陷）

1. **`ls -l` 的 `total` 行**：官方取 `st_blocks`（512 B 块），SYNC v1 的 `STAT` 只给
   mode/size/mtime，拿不到块数，我们按字节数折算，数值不同但每个文件的字段一致。
2. **未实现 `sendrecv_v2` / `stat_v2` / `ls_v2`**：仍走 SYNC v1，因此
   `ls` 是"每条目一次 STAT"，比官方的 `ls_v2` 多若干往返；1 MiB 传输用 64 KiB 分块，
   官方 `sendrecv_v2` 可用 1 MiB 分块。功能与正确性不受影响。
3. **官方 adb 客户端不能直接连我们的 server**：`host:version` 回报 42，而官方客户端
   期待自身版本号，会按设计"杀掉不匹配的 server 再自启"。这是 adb 客户端↔server 的
   版本绑定策略，不是协议缺陷；本项目的 client 与 server 是配套的。
