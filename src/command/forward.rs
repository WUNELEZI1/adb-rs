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

pub async fn run(client: &mut AdbClient, args: &ForwardArgs) -> Result<()> {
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
            format!("host:forward:{bind}{local};{remote}")
        }
    };
    let data = client.host_command(&service).await?;
    let text = String::from_utf8_lossy(&data);
    if matches!(args, ForwardArgs::List) {
        print!("List of forward connections\n{text}");
    } else {
        print!("{text}");
    }
    Ok(())
}
