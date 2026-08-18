//! Helpers for implementing `host:` commands on the server side.

use std::net::SocketAddr;

use anyhow::Result;

use crate::device::DeviceManager;

/// Render the `host:devices` listing. Matches adb's wire format: the fixed
/// `"List of devices attached\n"` header is always emitted (even with zero
/// devices — adb prints just the header line then), followed by one
/// `"<serial>\t<state>\n"` row per device.
pub async fn render_device_list(manager: &DeviceManager) -> String {
    let mut out = String::from("List of devices attached\n");
    for d in manager.list().await {
        out.push_str(&format!("{}\t{}\n", d.serial, d.state.as_str()));
    }
    out
}

/// Parse a `host:connect` / `host:disconnect` target like `1.2.3.4:5555`.
///
/// A bare host with no port defaults to the standard adb TCP port 5555.
pub fn parse_target_addr(target: &str) -> Result<SocketAddr> {
    if let Ok(a) = target.parse::<SocketAddr>() {
        return Ok(a);
    }
    if let Ok(a) = format!("{target}:5555").parse::<SocketAddr>() {
        return Ok(a);
    }
    anyhow::bail!("invalid address: {target}")
}
