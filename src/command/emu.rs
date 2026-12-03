//! `adb-rs emu <command>` — talk to an emulator console directly.
//!
//! The emulator exposes a telnet-style console on `127.0.0.1:5554` (one less
//! than the adb port 5555 for AVD #1). We read the greeting, optionally answer
//! the auth challenge with the token from `~/.emulator_console_auth_token`, send
//! the command, and print the console's reply — mirroring `adb emu`.

use crate::error::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

pub async fn run(command: &[String]) -> Result<()> {
    if command.is_empty() {
        crate::bail!("usage: adb-rs emu <command> [args...]");
    }
    let port = std::env::var("ANDROID_EMULATOR_CONSOLE_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(5554);

    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .with_context(|| {
            format!("cannot connect to emulator console on port {port} (is an emulator running?)")
        })?;
    let (r, mut w) = stream.split();
    let mut reader = BufReader::new(r);
    let mut line = String::new();

    // Greeting: read until the console's terminating "OK" line.
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        if line.trim() == "OK" {
            break;
        }
    }

    // Newer emulators require the auth token before accepting commands.
    if let Some(token) = emulator_auth_token() {
        w.write_all(format!("auth {token}\n").as_bytes()).await?;
        w.flush().await?;
        // Consume the auth reply up to and including its OK/KO line.
        loop {
            line.clear();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                break;
            }
            if line.starts_with("OK") || line.starts_with("KO") {
                break;
            }
        }
    }

    let cmd = format!("{}\n", command.join(" "));
    w.write_all(cmd.as_bytes()).await?;
    w.flush().await?;

    // Command reply: lines until the terminating OK/KO.
    let mut out = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }
        out.push_str(&line);
        if line.starts_with("OK") || line.starts_with("KO") {
            break;
        }
    }
    print!("{out}");
    Ok(())
}

/// Read the emulator console auth token, if one has been provisioned.
fn emulator_auth_token() -> Option<String> {
    let path = std::env::var("EMULATOR_AUTH_TOKEN")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .or_else(|| std::env::var("USERPROFILE").ok())
                .map(|h| std::path::Path::new(&h).join(".emulator_console_auth_token"))
        })?;
    let content = std::fs::read_to_string(path).ok()?;
    let token = content.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}
