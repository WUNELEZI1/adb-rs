//! `adb shell [options] [command...]`
//!
//! 默认走 Shell v2（stdout/stderr 分离 + 退出码）。`-x` 退回 v1 原始流，
//! `-t` 请求远端 PTY（全屏程序需要），`-n` 不转发本地 stdin，
//! `-e <char>` 指定交互式会话的退出字符。

use std::sync::Arc;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::Result;
use crate::protocol::shell_v2::{ShellV2Id, decode_frame, encode_message, shell_v2_service};
use std::io::{Read, Write};

#[derive(Debug, Default, Clone)]
pub struct ShellOpts {
    pub term: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    /// `-t`：请求远端 PTY。
    pub pty: bool,
    /// `-n`：不转发 stdin。
    pub no_stdin: bool,
    /// `-x`：关闭退出码与 stdout/stderr 分离，使用旧的 `shell:` 服务。
    pub no_exit_code: bool,
    /// `-e <char>`：交互式会话的退出字符。
    pub escape: Option<u8>,
}

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    command: Vec<String>,
    opts: ShellOpts,
) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    // AOSP 只在设备于 CNXN banner 里声明 `shell_v2` 时才用 v2 服务，
    // 否则退回 `shell:`（老设备如 Android 5.0 会把 `shell,v2:` 直接 CLSE）。
    // `-x` 显式强制 v1。必须在 transport() 之前查询特性（见 client.rs）。
    let use_v2 = !opts.no_exit_code && client.device_has_feature(&serial, "shell_v2");
    if use_v2 {
        run_v2(client, &serial, &command.join(" "), &opts)
    } else {
        run_v1(client, &serial, &command.join(" "), &opts)
    }
}

/// 旧协议：`shell:<cmd>` 原始字节流，没有退出码与 stderr 分离。
fn run_v1(client: &mut AdbClient, serial: &str, command: &str, opts: &ShellOpts) -> Result<()> {
    client.transport(serial)?;
    client.open_device_service(&format!("shell:{command}"))?;
    let stream = client.take_stream();
    let mut cw = stream.try_clone()?;
    let mut cr = stream;

    let reader = std::thread::spawn(move || {
        let mut out = std::io::stdout();
        let mut buf = [0u8; 8192];
        loop {
            match cr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if out.write_all(&buf[..n]).is_err() {
                        break;
                    }
                    let _ = out.flush();
                }
            }
        }
    });

    if !opts.no_stdin {
        let escape = opts.escape;
        let _ = std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 8192];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let end = escape
                            .and_then(|e| buf[..n].iter().position(|b| *b == e))
                            .unwrap_or(n);
                        if end > 0 && cw.write_all(&buf[..end]).is_err() {
                            return;
                        }
                        if end < n {
                            return; // 命中退出字符
                        }
                    }
                }
            }
        });
    }
    let _ = reader.join();
    Ok(())
}

fn run_v2(client: &mut AdbClient, serial: &str, command: &str, opts: &ShellOpts) -> Result<()> {
    client.transport(serial)?;
    let service = shell_v2_service(
        command,
        opts.term.as_deref(),
        opts.cols,
        opts.rows,
        opts.pty,
    );
    client.open_device_service(&service)?;
    let stream = client.take_stream();
    let mut cw = stream;
    let mut cr = cw.try_clone()?;

    // 终端尺寸：设备端 PTY 建立后按这个尺寸初始化。
    if opts.cols.is_some() || opts.rows.is_some() {
        let msg =
            crate::protocol::shell_v2::window_size(opts.rows.unwrap_or(0), opts.cols.unwrap_or(0));
        cw.write_all(&msg)?;
    }

    let exit_code = Arc::new(std::sync::Mutex::new(None));
    let exit_code_r = exit_code.clone();
    let reader = std::thread::spawn(move || {
        let mut buf: Vec<u8> = Vec::new();
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        loop {
            let mut chunk = [0u8; 8192];
            let n = match cr.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            while let Some((frame, consumed)) = decode_frame(&buf) {
                buf.drain(..consumed);
                match frame.id {
                    ShellV2Id::Stdout => {
                        if stdout.write_all(&frame.payload).is_err() {
                            return;
                        }
                        let _ = stdout.flush();
                    }
                    ShellV2Id::Stderr => {
                        if stderr.write_all(&frame.payload).is_err() {
                            return;
                        }
                        let _ = stderr.flush();
                    }
                    ShellV2Id::Exit => {
                        let code = frame.payload.first().copied().unwrap_or(255);
                        *exit_code_r.lock().unwrap() = Some(i32::from(code));
                    }
                    _ => {}
                }
            }
        }
    });

    if opts.no_stdin {
        let _ = cw.write_all(&encode_message(ShellV2Id::CloseStdin, &[]));
    } else {
        let escape = opts.escape;
        // 独立线程读 stdin（可能永久阻塞），主线程只等设备侧结束。
        let _ = std::thread::spawn(move || {
            let mut stdin = std::io::stdin();
            let mut chunk = [0u8; 8192];
            loop {
                match stdin.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let end = escape
                            .and_then(|e| chunk[..n].iter().position(|b| *b == e))
                            .unwrap_or(n);
                        if end > 0 {
                            let frame = encode_message(ShellV2Id::Stdin, &chunk[..end]);
                            if cw.write_all(&frame).is_err() {
                                return;
                            }
                        }
                        if end < n {
                            break; // 命中退出字符
                        }
                    }
                }
            }
            let _ = cw.write_all(&encode_message(ShellV2Id::CloseStdin, &[]));
        });
    }

    let _ = reader.join();
    let code = exit_code.lock().unwrap().unwrap_or(255);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}
