//! `adb shell [command...]` — implemented over the Shell v2 protocol so that
//! `stdout` and `stderr` are delivered separately and the command's exit code
//! is reported (the legacy `shell:` service cannot do either).

use std::sync::Arc;

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::shell_v2::{decode_frame, encode_message, shell_v2_service, ShellV2Id};

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    command: Vec<String>,
    term: Option<&str>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;

    let service = if command.is_empty() {
        shell_v2_service("", term, cols, rows)
    } else {
        shell_v2_service(&command.join(" "), term, cols, rows)
    };
    client.open_device_service(&service).await?;
    let stream = client.into_stream();
    let (mut cr, mut cw) = stream.into_split();

    // If a PTY size was requested, tell the device up front via a v2
    // WindowSizeChange frame (rows, cols, width_px=0, height_px=0).
    if cols.is_some() || rows.is_some() {
        let rows = rows.unwrap_or(0);
        let cols = cols.unwrap_or(0);
        let msg = crate::protocol::shell_v2::window_size(rows, cols);
        cw.write_all(&msg).await?;
    }

    let interactive = command.is_empty();
    let exit_code = Arc::new(std::sync::Mutex::new(None));

    // Reader: decode Shell v2 frames from the device, route stdout/stderr,
    // and capture the exit code.
    let exit_code_r = exit_code.clone();
    let mut reader = tokio::spawn(async move {
        let mut buf: Vec<u8> = Vec::new();
        let mut stdout = tokio::io::stdout();
        let mut stderr = tokio::io::stderr();
        loop {
            let mut chunk = [0u8; 8192];
            let n = match cr.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            // Decode as many complete frames as are buffered.
            loop {
                match decode_frame(&buf) {
                    Some((frame, consumed)) => {
                        buf.drain(..consumed);
                        match frame.id {
                            ShellV2Id::Stdout => {
                                if stdout.write_all(&frame.payload).await.is_err() {
                                    return;
                                }
                                let _ = stdout.flush().await;
                            }
                            ShellV2Id::Stderr => {
                                if stderr.write_all(&frame.payload).await.is_err() {
                                    return;
                                }
                                let _ = stderr.flush().await;
                            }
                            ShellV2Id::Exit => {
                                // AOSP sends exactly one byte. Keep draining frames
                                // until the transport closes so trailing output is not lost.
                                let code = frame.payload.first().copied().unwrap_or(255);
                                *exit_code_r.lock().unwrap() = Some(i32::from(code));
                            }
                            // Stdin/CloseStdin/WindowSize are host→device only;
                            // ignore anything unexpected.
                            _ => {}
                        }
                    }
                    None => break,
                }
            }
        }
    });

    // Writer: for interactive shells, pump local stdin into Stdin frames and
    // signal EOF with CloseStdin. For non-interactive commands there is no
    // stdin, so we send CloseStdin immediately so the device stops waiting.
    let mut writer = tokio::spawn(async move {
        if interactive {
            let mut stdin = tokio::io::stdin();
            let mut chunk = [0u8; 8192];
            loop {
                match stdin.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let frame = encode_message(ShellV2Id::Stdin, &chunk[..n]);
                        if cw.write_all(&frame).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        // Stdin reached EOF (interactive) or there never was any (batch):
        // tell the device the command's input is finished.
        let _ = cw
            .write_all(&encode_message(ShellV2Id::CloseStdin, &[]))
            .await;
    });

    // If the device closes an interactive shell while local stdin is still open,
    // joining both tasks would hang forever. Once the reader ends, cancel stdin;
    // if stdin ends first, keep reading until the remote command exits.
    tokio::select! {
        _ = &mut reader => {
            writer.abort();
            let _ = writer.await;
        }
        _ = &mut writer => {
            let _ = reader.await;
        }
    }

    // Mirror `adb shell`: propagate the one-byte remote status. A stream that
    // ends without an Exit frame is an abnormal termination and returns 255.
    let code = exit_code.lock().unwrap().unwrap_or(255);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}
