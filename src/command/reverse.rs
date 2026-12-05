//! `adb-rs reverse` — device-side port forwarding (device `tcp:<local>` ->
//! host `tcp:<remote>`), the inverse of `forward`.
//!
//! The `reverse:*` services are handled by **adbd** (the device daemon), so
//! every subcommand is a device service opened over the transport — exactly
//! what AOSP `adb reverse` does on the wire:
//!   * `reverse:<local>;<remote>`        bind a device-side listener
//!   * `reverse:list-forward`            list current reverses
//!   * `reverse:remove-forward:<local>`  remove one reverse
//!   * `reverse:remove-forward-all`      remove all reverses
//!
//! The forward form keeps the connection open like a tunnel: dropping the
//! stream would tear down the device listener, so it runs until Ctrl-C / EOF.

use crate::error::Result;
use std::io::Read;
use std::io::Write;

use crate::client::AdbClient;
use crate::command::resolve_serial;

/// Parsed `reverse` subcommand.
pub enum ReverseArgs {
    List,
    Remove(String),
    RemoveAll,
    Forward {
        local: String,
        remote: String,
        no_rebind: bool,
    },
}

pub fn run(client: &mut AdbClient, serial: Option<&str>, args: &ReverseArgs) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    let service = match args {
        ReverseArgs::List => "reverse:list-forward".to_string(),
        // 官方用 `killforward:<spec>`（`remove-forward:` 会被 adbd 拒绝）。
        ReverseArgs::Remove(local) => format!("reverse:killforward:{local}"),
        // 官方 adb 用的是 `killforward-all`（`remove-forward-all` 被 adbd
        // 回 FAIL "not a reverse forwarding command"，真机实测）。
        ReverseArgs::RemoveAll => "reverse:killforward-all".to_string(),
        ReverseArgs::Forward {
            local,
            remote,
            no_rebind,
        } => {
            // AOSP 的格式是 `reverse:[norebind:]forward:<device>;<host>`：
            // 缺少 `forward:` 前缀时 adbd 直接回 FAIL "not a reverse
            // forwarding command"（真机实测）。
            if *no_rebind {
                format!("reverse:norebind:forward:{local};{remote}")
            } else {
                format!("reverse:forward:{local};{remote}")
            }
        }
    };
    client.open_device_service(&service)?;
    let mut stream = client.take_stream();
    // 设备对 OPEN 的回复是 `OKAY`/`FAIL` + 4 位十六进制长度 + 负载。
    // 必须先消费掉，否则会把 "OKAY00048000" 当成业务输出打印（真机实测）。
    let status = crate::client::read_stream_status(&mut stream)?;
    let mut buf = [0u8; 4096];
    match args {
        // Long-lived tunnel: stream device bytes until the link closes.
        ReverseArgs::Forward { .. } => {
            // 官方 `adb reverse tcp:8000 tcp:8000` 会先打印设备端端口。
            let shown = String::from_utf8_lossy(&status);
            println!("{}", shown.trim_end_matches('\n'));
            let _ = std::io::stdout().flush();
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        print!("{}", String::from_utf8_lossy(&buf[..n]));
                        let _ = std::io::stdout().flush();
                    }
                }
            }
        }
        // Query/remove: 状态负载即结果（create 为端口号，list 为条目）。
        _ => {
            let shown = String::from_utf8_lossy(&status);
            println!("{}", shown.trim_end_matches('\n'));
            let mut out = Vec::new();
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                }
            }
            print!("{}", String::from_utf8_lossy(&out));
            let _ = std::io::stdout().flush();
        }
    }
    Ok(())
}
