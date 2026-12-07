//! 运行一条设备命令并捕获 stdout/stderr/退出码（Shell v2）。
//!
//! 给 `uninstall` / `install-multiple` / `bugreport` 这类需要「跑命令再读结果」
//! 的子命令复用，避免各自重复实现帧编解码。

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::error::Result;
use crate::protocol::shell_v2::{ShellV2Id, encode_message, read_frames};

/// 在指定设备上执行 `command`，可选地喂入 `stdin`。
///
/// 返回 `(stdout, stderr, exit_code)`。设备未给退出码时按 AOSP 约定记为 255。
pub fn capture(
    client: &mut AdbClient,
    serial: &str,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
    // 老设备（无 shell_v2 feature）用 `shell:` 服务：stdout/stderr 混合，
    // 无退出码通道，按 AOSP 约定记为 255（调用方通常只看 stdout）。
    if !client.device_has_feature(serial, "shell_v2") {
        return capture_v1(client, serial, command, stdin);
    }
    client.transport(serial)?;
    // `raw` 让设备不要分配 PTY，输出按字节原样返回。
    client.open_device_service(&format!("shell,v2,raw:{command}"))?;
    let stream = client.take_stream();
    let mut wr = stream.try_clone()?;
    let mut rd = stream;

    if let Some(data) = stdin
        && !data.is_empty()
    {
        wr.write_all(&encode_message(ShellV2Id::Stdin, data))?;
    }
    wr.write_all(&encode_message(ShellV2Id::CloseStdin, &[]))?;
    let _ = wr.flush();

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut code = None;
    read_frames(&mut rd, |frame| match frame.id {
        ShellV2Id::Stdout => out.extend_from_slice(&frame.payload),
        ShellV2Id::Stderr => err.extend_from_slice(&frame.payload),
        ShellV2Id::Exit => code = frame.payload.first().map(|b| i32::from(*b)),
        _ => {}
    })?;
    Ok((out, err, code.unwrap_or(255)))
}

/// v1 回退：`shell:<cmd>` 原始流，stdout/stderr 混合，无退出码。
fn capture_v1(
    client: &mut AdbClient,
    serial: &str,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
    client.transport(serial)?;
    client.open_device_service(&format!("shell:{command}"))?;
    let mut stream = client.take_stream();
    if let Some(data) = stdin
        && !data.is_empty()
    {
        stream.write_all(data)?;
    }
    // 关闭写半边，让设备知道 stdin 结束（v1 无显式 CloseStdin 帧）。
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    Ok((out, Vec::new(), 255))
}

/// 执行并返回 stdout 文本；退出码非 0 时报错（错误信息含 stderr）。
pub fn capture_ok(client: &mut AdbClient, serial: &str, command: &str) -> Result<String> {
    let (out, err, code) = capture(client, serial, command, None)?;
    if code != 0 {
        let msg = String::from_utf8_lossy(&err);
        let msg = msg.trim();
        crate::bail!(
            "`{command}` failed (exit {code}){}",
            if msg.is_empty() {
                String::new()
            } else {
                format!(": {msg}")
            }
        );
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}
