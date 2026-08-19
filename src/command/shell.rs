//! `adb shell [command...]`

use anyhow::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::shell::shell_service;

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
        shell_service("", term, cols, rows) // interactive shell
    } else {
        shell_service(&command.join(" "), term, cols, rows)
    };
    client.open_device_service(&service).await?;
    let stream = client.into_stream();
    let (mut cr, mut cw) = stream.into_split();

    if command.is_empty() {
        // Interactive: bridge stdin<->device and device<->stdout.
        let mut stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        let w = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        let r = tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            let mut out = stdout;
            loop {
                match cr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if out.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                        let _ = out.flush().await;
                    }
                }
            }
        });
        let _ = tokio::join!(w, r);
    } else {
        // Non-interactive: stream device output to stdout.
        let mut stdout = tokio::io::stdout();
        let mut buf = [0u8; 4096];
        loop {
            match cr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    stdout.write_all(&buf[..n]).await?;
                    stdout.flush().await?;
                }
            }
        }
    }
    Ok(())
}
