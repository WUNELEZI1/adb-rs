//! Helpers for implementing `host:` commands on the server side.

use std::net::SocketAddr;

use crate::error::Result;

use crate::device::DeviceManager;
use crate::device::state::ConnectionKind;

/// Render the `host:devices` listing. Matches adb's wire format: the fixed
/// `"List of devices attached\n"` header is always emitted (even with zero
/// devices — adb prints just the header line then), followed by one
/// `"<serial>\t<state>\n"` row per device.
pub fn render_device_list(manager: &DeviceManager) -> String {
    let mut out = String::from("List of devices attached\n");
    for d in manager.list() {
        out.push_str(&format!("{}\t{}\n", d.serial, d.state.as_str()));
    }
    out
}

/// Render the `host:devices-l` long listing: each row gains a transport-kind
/// column (`usb` / `tcp`) so a client can tell USB from wireless devices
/// without guessing from the serial format.
pub fn render_device_list_long(manager: &DeviceManager) -> String {
    let mut out = String::from("List of devices attached\n");
    for d in manager.list() {
        let kind = match d.kind {
            ConnectionKind::Usb => "usb",
            ConnectionKind::Tcp => "tcp",
        };
        out.push_str(&format!("{}\t{}\t{}\n", d.serial, d.state.as_str(), kind));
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
    crate::bail!("invalid address: {target}")
}

/// The comma-separated feature string reported by `host:features`.
///
/// This advertises the subset of AOSP adb features that adb-rs actually
/// implements, so a peer (or the user) can introspect capabilities. It is kept
/// honest: every token here corresponds to code in this crate.
pub fn features() -> &'static str {
    // 只列真正实现的特性：shell v2 已实现（`shell,v2` 服务 + 帧编解码）；
    // 文件传输走 SYNC v1（SEND/RECV/STAT/LIST），未实现 sendrecv_v2 与
    // ls_v2/stat_v2，因此不声明它们——声明了会让对端选择我们没有的协议。
    "shell_v2"
}
