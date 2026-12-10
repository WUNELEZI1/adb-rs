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
        // Official adb uses `killforward:<spec>` (`remove-forward:` is rejected by adbd).
        ReverseArgs::Remove(local) => format!("reverse:killforward:{local}"),
        // Official adb uses `killforward-all` (`remove-forward-all` is answered
        // with FAIL "not a reverse forwarding command"; verified on a real device).
        ReverseArgs::RemoveAll => "reverse:killforward-all".to_string(),
        ReverseArgs::Forward {
            local,
            remote,
            no_rebind,
        } => {
            // AOSP's format is `reverse:[norebind:]forward:<device>;<host>`:
            // without the `forward:` prefix adbd answers FAIL "not a reverse
            // forwarding command" (verified on a real device).
            if *no_rebind {
                format!("reverse:norebind:forward:{local};{remote}")
            } else {
                format!("reverse:forward:{local};{remote}")
            }
        }
    };
    client.open_device_service(&service)?;
    let mut stream = client.take_stream();
    // The device replies to OPEN with `OKAY`/`FAIL` + 4-hex length + payload.
    // It must be consumed first or "OKAY00048000" is printed as payload (verified on a real device).
    let status = crate::client::read_stream_status(&mut stream)?;
    let mut buf = [0u8; 4096];
    match args {
        // Long-lived tunnel: stream device bytes until the link closes.
        ReverseArgs::Forward { .. } => {
            // Official `adb reverse tcp:8000 tcp:8000` prints the device-side port first.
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
        // Query/remove: the status payload is the result (port for create, entries for list).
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
