//! CLI command implementations. Each module maps a subcommand onto the
//! appropriate client/server interaction.

pub mod devices;
pub mod emu;
pub mod exec;
pub mod extra;
pub mod forward;
pub mod install;
pub mod jdwp;
pub mod logcat;
pub mod ls;
pub mod mdns;
pub mod pull;
pub mod push;
pub mod reboot;
pub mod reverse;
pub mod root;
pub mod screencap;
pub mod shell;
pub mod shell_exec;
pub mod tcpip;
pub mod wait_for_device;

use crate::error::Result;

use crate::client::AdbClient;

/// Resolve the target device serial: explicit `-s`, else a single online device.
pub fn resolve_serial(client: &mut AdbClient, specified: Option<&str>) -> Result<String> {
    if let Some(s) = specified {
        return Ok(s.to_string());
    }
    let data = client.host_command("host:devices")?;
    let text = String::from_utf8_lossy(&data);
    let online: Vec<String> = text
        .lines()
        .filter(|l| l.ends_with("device"))
        .filter_map(|l| l.split('\t').next().map(|s| s.to_string()))
        .collect();
    match online.len() {
        0 => crate::bail!("no devices/emulators found"),
        1 => Ok(online[0].clone()),
        _ => crate::bail!("multiple devices; please specify -s <serial>"),
    }
}
