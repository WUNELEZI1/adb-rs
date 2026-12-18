//! Helpers for implementing `host:` commands on the server side.

use std::net::SocketAddr;

use crate::error::Result;
use crate::protocol::proto::messages::ServerStatus;

use crate::device::DeviceManager;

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
    // Matches AOSP: `<serial>\t<state> product:.. model:.. device:.. transport_id:N`
    // Fields come from the device CNXN banner; unknown fields are omitted rather than printed empty.
    let mut out = String::from("List of devices attached\n");
    for d in manager.list() {
        let info = d.connection.info();
        let mut line = format!("{}\t{}", d.serial, d.state.as_str());
        // AOSP replaces whitespace in properties with '_' in `devices -l` (model names often contain spaces),
        // otherwise column widths and field splitting break.
        let esc = |v: &str| v.replace(' ', "_");
        if !info.product.is_empty() {
            line.push_str(&format!(" product:{}", esc(&info.product)));
        }
        if !info.model.is_empty() {
            line.push_str(&format!(" model:{}", esc(&info.model)));
        }
        if !info.device.is_empty() {
            line.push_str(&format!(" device:{}", esc(&info.device)));
        }
        line.push_str(&format!(" transport_id:{}", d.transport_id));
        out.push_str(&line);
        out.push('\n');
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
    // List only features that are truly implemented. Every entry below is either a protocol
    // we speak directly or a device service we proxy verbatim:
    //
    //   shell_v2 / stat_v2 / ls_v2 / sendrecv_v2   protocol implementations
    //   sendrecv_v2_lz4                            in-tree LZ4 codec (src/protocol/lz4.rs)
    //   cmd                                        `cmd:` service, proxied verbatim
    //   remount_shell                              `remount:` service, used by `adb remount`
    //   devraw                                     `raw` services, proxied verbatim
    //   fixed_push_mkdir                           push never sends a SEND for directories,
    //                                              it lets adbd mkdir the parents
    //
    // sendrecv_v2_lz4 must be advertised here even though the decision to use it is driven by
    // the *device's* banner: AOSP intersects both feature sets in `CanUseFeature`, so a peer
    // that checks the intersection would otherwise refuse the flag we send.
    //
    // Deliberately absent: abb/abb_exec (needs fd passing over the socket),
    // openscreen_mdns, delayed_ack, sendrecv_v2_brotli/zstd, libusb.
    // `push_sync` is a host-tool capability and lives in `host:host-features`, not here.
    "shell_v2,stat_v2,ls_v2,cmd,remount_shell,devraw,fixed_push_mkdir,sendrecv_v2,sendrecv_v2_lz4,sendrecv_v2_dry_run_send,fixed_push_symlink_timestamp,apex,track_app,devicetracker_proto_format,app_info,server_status"
}

/// Features the *host tool* itself implements (`host:host-features`).
pub fn host_features() -> String {
    format!("{},push_sync", features())
}

/// Build the `AdbServerStatus` reported by `host:server-status`.
pub fn server_status() -> ServerStatus {
    let current_exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let burst = std::env::var_os("ADB_BURST_MODE").is_some_and(|v| v == "1");
    ServerStatus {
        // adb-rs uses WinUSB directly on Windows, matching AOSP's native backend.
        usb_backend: 1,
        usb_backend_forced: std::env::var_os("ADB_LIBUSB").is_some(),
        mdns_backend: 2,
        mdns_backend_forced: std::env::var_os("ADB_MDNS_OPENSCREEN").is_some(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        build: String::new(),
        executable_absolute_path: current_exe,
        log_absolute_path: String::new(),
        os: std::env::consts::OS.to_string(),
        trace_level: Some(if crate::log::debug_enabled() {
            "all".to_string()
        } else {
            "off".to_string()
        }),
        burst_mode: Some(burst),
        mdns_enabled: Some(true),
    }
}
