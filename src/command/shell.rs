//! `adb shell [options] [command...]`
//!
//! Uses Shell v2 by default (separate stdout/stderr plus exit code). `-x` falls back to the v1 raw stream,
//! `-t` requests a remote PTY (needed by full-screen programs), `-n` skips local stdin forwarding,
//! and `-e <char>` sets the escape character for interactive sessions.

use std::sync::Arc;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::console::enable_raw_mode;
use crate::error::Result;
use crate::protocol::shell_v2::{ShellV2Id, encode_message, read_frames, shell_v2_service};
use std::io::{Read, Write};

#[derive(Debug, Default, Clone)]
pub struct ShellOpts {
    pub term: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
    /// `-t`: request a remote PTY.
    pub pty: bool,
    /// `-n`: do not forward stdin.
    pub no_stdin: bool,
    /// `-x`: disable exit code and stdout/stderr separation, using the legacy `shell:` service.
    pub no_exit_code: bool,
    /// `-e <char>`: escape character for interactive sessions.
    pub escape: Option<u8>,
}

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    command: Vec<String>,
    opts: ShellOpts,
) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    // AOSP uses the v2 service only when the device declares `shell_v2` in its CNXN banner;
    // otherwise it falls back to `shell:` (Android 5.0, for example, answers `shell,v2:` with CLSE).
    // `-x` forces v1 explicitly. Features must be queried before transport() (see client.rs).
    let use_v2 = !opts.no_exit_code && client.device_has_feature(&serial, "shell_v2");
    // An interactive session (no command given) must disable the local console
    // echo, otherwise every keystroke shows up twice: once from Windows and
    // once from the device's PTY.
    let _raw = if command.is_empty() {
        Some(enable_raw_mode())
    } else {
        None
    };
    if use_v2 {
        run_v2(client, &serial, &command.join(" "), &opts)
    } else {
        run_v1(client, &serial, &command.join(" "), &opts)
    }
}

/// Legacy protocol: raw byte stream over `shell:<cmd>`, with no exit code or stderr separation.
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
                            return; // escape character hit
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

    // Terminal size: the device PTY is initialised with these dimensions.
    if opts.cols.is_some() || opts.rows.is_some() {
        let msg =
            crate::protocol::shell_v2::window_size(opts.rows.unwrap_or(0), opts.cols.unwrap_or(0));
        cw.write_all(&msg)?;
    }

    let exit_code = Arc::new(std::sync::Mutex::new(None));
    let exit_code_r = exit_code.clone();
    let reader = std::thread::spawn(move || {
        let mut stdout = std::io::stdout();
        let mut stderr = std::io::stderr();
        let mut broken = false;
        let _ = read_frames(&mut cr, |frame| {
            if broken {
                return;
            }
            match frame.id {
                ShellV2Id::Stdout => {
                    if stdout.write_all(&frame.payload).is_err() {
                        broken = true;
                        return;
                    }
                    let _ = stdout.flush();
                }
                ShellV2Id::Stderr => {
                    if stderr.write_all(&frame.payload).is_err() {
                        broken = true;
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
        });
    });

    if opts.no_stdin {
        let _ = cw.write_all(&encode_message(ShellV2Id::CloseStdin, &[]));
    } else {
        let escape = opts.escape;
        // A dedicated thread reads stdin (it may block forever); the main thread waits for the device side.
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
                            break; // escape character hit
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
