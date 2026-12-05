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
    // 带上设备序列号（`host-serial:<serial>:forward:`），与 AOSP 客户端一致：
    // 这样多设备时转发绑定到明确目标，`--list` 也能显示归属设备。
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
    // 与官方一致：`--list` 输出 `<serial> <local> <remote>` 行（无表头），
    // `--remove` / `--remove-all` 静默成功。
    match args {
        ForwardArgs::Remove(_) | ForwardArgs::RemoveAll => {}
        // 官方 `adb forward --list` 在负载后再补一个换行（空列表也输出一行空行）。
        ForwardArgs::List => println!("{text}"),
        _ => print!("{text}"),
    }
    Ok(())
}
