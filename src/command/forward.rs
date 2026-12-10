//! `adb forward [--list | --remove <local> | --remove-all] <local> <remote>`
//!
//! Forwards a host-side TCP port to a device-side port. All forms are host
//! services (the adb server owns the host-side listener):
//!   * `host:forward:<local>;<remote>`            (with optional `norebind:`)
//!   * `host:list-forward`
//!   * `host:forward:remove:<local>`
//!   * `host:forward:remove-all`

use crate::error::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;

/// Parsed `forward` subcommand.
pub enum ForwardArgs {
    List,
    Remove(String),
    RemoveAll,
    Forward {
        local: String,
        remote: String,
        no_rebind: bool,
    },
}

pub fn run(client: &mut AdbClient, serial: Option<&str>, args: &ForwardArgs) -> Result<()> {
    // Include the device serial (`host-serial:<serial>:forward:`), matching the AOSP client:
    // forwards bind to an explicit device with multiple devices attached, and `--list` shows the owner.
    let target = match args {
        ForwardArgs::Forward { .. } => Some(resolve_serial(client, serial)?),
        _ => None,
    };
    let service = match args {
        ForwardArgs::List => "host:list-forward".to_string(),
        ForwardArgs::Remove(local) => format!("host:forward:remove:{local}"),
        ForwardArgs::RemoveAll => "host:forward:remove-all".to_string(),
        ForwardArgs::Forward {
            local,
            remote,
            no_rebind,
        } => {
            let bind = if *no_rebind { "norebind:" } else { "" };
            match &target {
                Some(s) => format!("host-serial:{s}:forward:{bind}{local};{remote}"),
                None => format!("host:forward:{bind}{local};{remote}"),
            }
        }
    };
    let data = client.host_command(&service)?;
    let text = String::from_utf8_lossy(&data);
    // Matches official adb: `--list` prints `<serial> <local> <remote>` rows (no header),
    // and `--remove` / `--remove-all` succeed silently.
    match args {
        ForwardArgs::Remove(_) | ForwardArgs::RemoveAll => {}
        // Official `adb forward --list` appends a newline after the payload (even for an empty list).
        ForwardArgs::List => println!("{text}"),
        _ => print!("{text}"),
    }
    Ok(())
}
