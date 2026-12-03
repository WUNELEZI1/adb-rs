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
use std::io::Write;
use tokio::io::AsyncReadExt;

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

pub async fn run(client: &mut AdbClient, serial: Option<&str>, args: &ReverseArgs) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    let service = match args {
        ReverseArgs::List => "reverse:list-forward".to_string(),
        ReverseArgs::Remove(local) => format!("reverse:remove-forward:{local}"),
        ReverseArgs::RemoveAll => "reverse:remove-forward-all".to_string(),
        ReverseArgs::Forward {
            local,
            remote,
            no_rebind,
        } => {
            let bind = if *no_rebind { "norebind:" } else { "" };
            format!("reverse:{bind}{local};{remote}")
        }
    };
    client.open_device_service(&service).await?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 4096];
    match args {
        // Long-lived tunnel: stream device bytes until the link closes.
        ReverseArgs::Forward { .. } => loop {
            match stream.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    print!("{}", String::from_utf8_lossy(&buf[..n]));
                    let _ = std::io::stdout().flush();
                }
            }
        },
        // Query/remove: read adbd's reply and exit.
        _ => {
            let mut out = Vec::new();
            loop {
                match stream.read(&mut buf).await {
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
