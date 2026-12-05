//! 运行一条设备命令并捕获 stdout/stderr/退出码（Shell v2）。
//!
//! 给 `uninstall` / `install-multiple` / `bugreport` 这类需要「跑命令再读结果」
//! 的子命令复用，避免各自重复实现帧编解码。

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::error::Result;
use crate::protocol::shell_v2::{ShellV2Id, decode_frame, encode_message};

/// 在指定设备上执行 `command`，可选地喂入 `stdin`。
///
/// 返回 `(stdout, stderr, exit_code)`。设备未给退出码时按 AOSP 约定记为 255。
pub fn capture(
    client: &mut AdbClient,
    serial: &str,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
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
    let mut buf = Vec::new();
    loop {
        let mut chunk = [0u8; 8192];
        let n = match rd.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some((frame, used)) = decode_frame(&buf) {
            buf.drain(..used);
            match frame.id {
                ShellV2Id::Stdout => out.extend_from_slice(&frame.payload),
                ShellV2Id::Stderr => err.extend_from_slice(&frame.payload),
                ShellV2Id::Exit => {
                    code = frame.payload.first().map(|b| i32::from(*b));
                }
                _ => {}
            }
        }
    }
    Ok((out, err, code.unwrap_or(255)))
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
