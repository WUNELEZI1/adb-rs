//! ADB client: connects to the local `adb-rs` server (auto-starting it if
//! absent) and speaks the `host:` / `transport:` / device-service protocol.

use std::process::Command;

use crate::error::{Context, Result};
use std::io::{Read, Write};
use std::net::TcpStream;

use crate::server::ADB_SERVER_PORT;
use crate::server::packet::{encode_local, read_local_message};

/// A connection to the local ADB server.
pub struct AdbClient {
    stream: Option<TcpStream>,
}

impl AdbClient {
    /// Connect to the local server, launching it if it is not already running.
    ///
    /// `debug` is forwarded to the spawned server child as `RUST_LOG` so the
    /// device-side USB/handshake logs are visible when `--debug` is passed to
    /// the client command.
    pub fn connect(debug: bool) -> Result<Self> {
        let stream = match TcpStream::connect(("127.0.0.1", ADB_SERVER_PORT)) {
            Ok(s) => s,
            Err(_) => {
                let exe = std::env::current_exe().context("locate current executable")?;
                // Launch our own binary in server mode.
                let mut cmd = Command::new(&exe);
                cmd.arg("server");
                if debug {
                    cmd.env("RUST_LOG", "adb_rs=debug");
                }
                // A daemon must not inherit the parent's stdio. If it does, the
                // caller's pipe never sees EOF (e.g. `adb-rs devices | cat`
                // hangs) because the long-lived server keeps the write end open.
                // Default to null; ADB_RS_SERVER_LOG=<path> captures logs.
                let log = std::env::var_os("ADB_RS_SERVER_LOG").and_then(|path| {
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .ok()
                });
                match log.and_then(|f| f.try_clone().ok().map(|c| (f, c))) {
                    Some((out, err)) => {
                        cmd.stdout(std::process::Stdio::from(out));
                        cmd.stderr(std::process::Stdio::from(err));
                    }
                    None => {
                        cmd.stdout(std::process::Stdio::null());
                        cmd.stderr(std::process::Stdio::null());
                    }
                }
                cmd.stdin(std::process::Stdio::null());
                // Detach the server from the client's console/process group so
                // that Ctrl-C on the foreground command does not also kill the
                // long-lived server. Unix: new session; Windows: a detached
                // process that does not attach to the parent console.
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    cmd.process_group(0);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const DETACHED_PROCESS: u32 = 0x0000_0008;
                    cmd.creation_flags(DETACHED_PROCESS);
                }
                let _ = cmd.spawn();
                let mut last = None;
                let mut connected = None;
                for _ in 0..25 {
                    match TcpStream::connect(("127.0.0.1", ADB_SERVER_PORT)) {
                        Ok(s) => {
                            connected = Some(s);
                            break;
                        }
                        Err(e) => {
                            last = Some(e);
                            std::thread::sleep(std::time::Duration::from_millis(200));
                        }
                    }
                }
                connected.ok_or_else(|| {
                    crate::anyhow!(
                        "failed to start/connect adb server: {}",
                        last.map(|e| e.to_string()).unwrap_or_default()
                    )
                })?
            }
        };
        let mut client = Self {
            stream: Some(stream),
        };
        // Verify the daemon on 5037 is *our* server, not a foreign `adb.exe`.
        // Our client and Google's adb speak subtly different streams; talking to
        // the wrong daemon produces confusing "early eof" errors and misattributed
        // `devices` output. We probe a service only `adb-rs` answers.
        client.ensure_our_server()?;
        Ok(client)
    }

    /// Confirm the connected daemon is `adb-rs` (not a foreign adb daemon).
    fn ensure_our_server(&mut self) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(b"host:adb-rs"))?;
        stream.flush()?;
        let mut status = [0u8; 4];
        stream.read_exact(&mut status).context(
            "the daemon on port 5037 closed the connection — another adb daemon \
             (adb.exe) is likely occupying it",
        )?;
        if &status == b"OKAY" {
            // Our server answered the probe; consume its payload and continue.
            let _ = read_local_message(stream);
            Ok(())
        } else if &status == b"FAIL" {
            let _ = read_local_message(stream);
            #[cfg(windows)]
            let hint = "adb kill-server 或 taskkill /F /IM adb.exe";
            #[cfg(not(windows))]
            let hint = "adb kill-server 或 pkill -f 'adb.*server'";
            crate::bail!(
                "adb-rs server is not running — another adb daemon (adb.exe) is \
                 occupying port 5037. Stop it first (e.g. {hint}) so adb-rs can \
                 start its own server."
            )
        } else {
            crate::bail!("unexpected response from the daemon on port 5037")
        }
    }

    /// Send a `host:` command and return the OKAY payload (or fail).
    /// 与 [`host_command`] 相同，但把 FAIL 的负载原样返回而不当作错误。
    ///
    /// `host:connect` 需要它：官方 `adb connect` 在解析失败时打印
    /// "failed to resolve host: ..." 并以 0 退出。
    pub fn host_command_raw(&mut self, service: &str) -> Result<(bool, Vec<u8>)> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(service.as_bytes()))?;
        stream.flush()?;
        read_status(stream)
    }

    pub fn host_command(&mut self, service: &str) -> Result<Vec<u8>> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(service.as_bytes()))?;
        stream.flush()?;
        let (ok, data) = read_status(stream)?;
        if !ok {
            crate::bail!("adb: {}", String::from_utf8_lossy(&data));
        }
        Ok(data)
    }

    /// 设备声明的特性列表（来自 CNXN banner），失败时返回空集。
    pub fn device_features(&mut self, serial: &str) -> Vec<String> {
        match self.host_command(&format!("host:device-features:{serial}")) {
            Ok(d) => String::from_utf8_lossy(&d)
                .split(',')
                .filter(|x| !x.is_empty())
                .map(|x| x.to_string())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 设备是否声明了某个 CNXN 特性（如 `shell_v2`、`stat_v2`）。
    ///
    /// 老的 adbd（Android < 8，协议版本 `A_VERSION_MIN`）不声明任何 feature，
    /// 此时必须回退到 v1 服务（`shell:` 等），否则设备会以 CLSE 拒绝 v2 服务。
    pub fn device_has_feature(&mut self, serial: &str, feature: &str) -> bool {
        self.device_features(serial).iter().any(|f| f == feature)
    }

    /// Select a device transport. After this, the socket expects exactly one
    /// device-service message, then switches to raw device streaming.
    pub fn transport(&mut self, serial: &str) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(format!("host:transport:{serial}").as_bytes()))?;
        stream.flush()?;
        let mut s = [0u8; 4];
        stream
            .read_exact(&mut s)

            .context("adb server closed the connection unexpectedly (is another adb daemon occupying port 5037?)")?;
        if &s == b"OKAY" {
            Ok(())
        } else if &s == b"FAIL" {
            let msg = read_local_message(stream)?;
            crate::bail!("adb: {}", String::from_utf8_lossy(&msg))
        } else {
            crate::bail!("adb: bad status from server")
        }
    }

    /// Send the device-service request (after [`transport`]). The socket then
    /// carries raw device bytes.
    pub fn open_device_service(&mut self, service: &str) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(service.as_bytes()))?;
        stream.flush()?;
        Ok(())
    }

    /// Take ownership of the underlying socket (for raw proxying).
    pub fn take_stream(&mut self) -> TcpStream {
        self.stream.take().expect("stream already taken")
    }
}

/// 读取设备服务 OPEN 之后的状态帧：`OKAY`/`FAIL` + 4 位十六进制长度 + 负载。
///
/// 用于接管裸流后仍需先消费状态行的命令（如 `reverse:`）。
pub fn read_stream_status(stream: &mut TcpStream) -> Result<Vec<u8>> {
    // adbd 对 `reverse:` 的两种回复（真机实测）：
    //   * 绑定/删除：`OKAY` + 4 位十六进制长度 + 负载
    //   * 列表：      4 位十六进制长度 + 负载（没有 OKAY 前缀）
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    match &head {
        b"OKAY" => {
            // 绑定类回复是 `OKAY` + 4 位十六进制长度 + 负载；
            // `killforward*` 只回 4 字节 `OKAY` 就关闭，没有长度字段。
            let mut len4 = [0u8; 4];
            if stream.read_exact(&mut len4).is_err() {
                return Ok(Vec::new());
            }
            match std::str::from_utf8(&len4)
                .ok()
                .and_then(|t| usize::from_str_radix(t, 16).ok())
            {
                Some(n) => {
                    let mut buf = vec![0u8; n];
                    if n > 0 {
                        stream.read_exact(&mut buf)?;
                    }
                    Ok(buf)
                }
                None => Ok(len4.to_vec()),
            }
        }
        b"FAIL" => {
            let msg = read_local_message(stream)?;
            crate::bail!("adb: {}", String::from_utf8_lossy(&msg).trim_end());
        }
        _ => {
            let text = std::str::from_utf8(&head)
                .map_err(|_| crate::anyhow!("adb: bad status {:?}", head))?;
            let len = usize::from_str_radix(text, 16)
                .map_err(|_| crate::anyhow!("adb: bad status {:?}", head))?;
            let mut buf = vec![0u8; len];
            if len > 0 {
                stream.read_exact(&mut buf)?;
            }
            Ok(buf)
        }
    }
}

/// Read a 4-byte status (`OKAY`/`FAIL`) and, for OKAY, the following payload.
fn read_status(stream: &mut TcpStream) -> Result<(bool, Vec<u8>)> {
    let mut s = [0u8; 4];
    stream
        .read_exact(&mut s)

        .context("adb server closed the connection unexpectedly (is another adb daemon occupying port 5037?)")?;
    if &s == b"OKAY" {
        let data = read_local_message(stream)?;
        Ok((true, data))
    } else if &s == b"FAIL" {
        let data = read_local_message(stream)?;
        Ok((false, data))
    } else {
        crate::bail!("adb: bad status {:?}", s)
    }
}

/// backup/restore 窥探设备响应的超时（毫秒）。设备端需 GUI 确认，超时后
/// 按官方行为提示用户，而不是无限等待。
pub fn default_read_timeout_ms() -> u64 {
    10_000
}
