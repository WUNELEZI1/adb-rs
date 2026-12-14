//! `adb remount` / `adb disable-verity` / `adb enable-verity`: device-side admin
//! services whose output is printed verbatim.

use crate::client::AdbClient;
use crate::command::drain_stream;
use crate::command::resolve_serial;
use crate::error::Result;

/// Open a device service whose output we only read (remount / verity).
fn service_output(client: &mut AdbClient, serial: &str, service: &str) -> Result<String> {
    client.transport(serial)?;
    client.open_device_service(service)?;
    Ok(String::from_utf8_lossy(&drain_stream(client.take_stream())).into_owned())
}

pub fn run(client: &mut AdbClient, serial: Option<&str>, force: bool) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let service = if force { "remount:-R" } else { "remount:" };
    let text = service_output(client, &s, service)?;
    print!("{text}");
    if text.to_ascii_lowercase().contains("remount failed") {
        crate::bail!("remount failed");
    }
    Ok(())
}

pub fn verity(client: &mut AdbClient, serial: Option<&str>, disable: bool) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let service = if disable {
        "disable-verity:"
    } else {
        "enable-verity:"
    };
    let text = service_output(client, &s, service)?;
    print!("{text}");
    let lower = text.to_ascii_lowercase();
    if lower.contains("error") || lower.contains("failed") {
        crate::bail!("`{service}` reported an error");
    }
    Ok(())
}
