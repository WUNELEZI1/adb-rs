//! Protobuf TextFormat rendering for the messages adb speaks.
//!
//! AOSP shells out to `google::protobuf::TextFormat::PrintToString`; this
//! reproduces the same `field: value` / nested `{ ... }` layout so scripts that
//! parse official `adb server-status`/`track-app` output keep working.

use crate::protocol::proto::messages::{AppProcesses, DevicesProto, ProcessEntry, ServerStatus};

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\{:03o}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn line(out: &mut String, indent: usize, text: &str) {
    for _ in 0..indent {
        out.push_str("  ");
    }
    out.push_str(text);
    out.push('\n');
}

fn usb_backend_name(v: u32) -> &'static str {
    match v {
        1 => "NATIVE",
        2 => "LIBUSB",
        _ => "UNKNOWN_USB",
    }
}

fn mdns_backend_name(v: u32) -> &'static str {
    match v {
        1 => "BONJOUR",
        2 => "OPENSCREEN",
        _ => "UNKNOWN_MDNS",
    }
}

pub fn server_status_text(s: &ServerStatus) -> String {
    let mut out = String::new();
    if s.usb_backend != 0 {
        line(
            &mut out,
            0,
            &format!("usb_backend: {}", usb_backend_name(s.usb_backend)),
        );
    }
    if s.usb_backend_forced {
        line(&mut out, 0, "usb_backend_forced: true");
    }
    if s.mdns_backend != 0 {
        line(
            &mut out,
            0,
            &format!("mdns_backend: {}", mdns_backend_name(s.mdns_backend)),
        );
    }
    if s.mdns_backend_forced {
        line(&mut out, 0, "mdns_backend_forced: true");
    }
    if !s.version.is_empty() {
        line(&mut out, 0, &format!("version: {}", quote(&s.version)));
    }
    if !s.build.is_empty() {
        line(&mut out, 0, &format!("build: {}", quote(&s.build)));
    }
    if !s.executable_absolute_path.is_empty() {
        line(
            &mut out,
            0,
            &format!(
                "executable_absolute_path: {}",
                quote(&s.executable_absolute_path)
            ),
        );
    }
    if !s.log_absolute_path.is_empty() {
        line(
            &mut out,
            0,
            &format!("log_absolute_path: {}", quote(&s.log_absolute_path)),
        );
    }
    if !s.os.is_empty() {
        line(&mut out, 0, &format!("os: {}", quote(&s.os)));
    }
    if let Some(t) = &s.trace_level {
        line(&mut out, 0, &format!("trace_level: {}", quote(t)));
    }
    if let Some(b) = s.burst_mode {
        line(&mut out, 0, &format!("burst_mode: {b}"));
    }
    if let Some(b) = s.mdns_enabled {
        line(&mut out, 0, &format!("mdns_enabled: {b}"));
    }
    out
}

fn state_name(v: u32) -> &'static str {
    match v {
        1 => "CONNECTING",
        2 => "AUTHORIZING",
        3 => "UNAUTHORIZED",
        4 => "NOPERMISSION",
        5 => "DETACHED",
        6 => "OFFLINE",
        7 => "BOOTLOADER",
        8 => "DEVICE",
        9 => "HOST",
        10 => "RECOVERY",
        11 => "SIDELOAD",
        12 => "RESCUE",
        _ => "ANY",
    }
}

fn connection_name(v: u32) -> Option<&'static str> {
    match v {
        1 => Some("USB"),
        2 => Some("SOCKET"),
        _ => None,
    }
}

pub fn devices_text(list: &DevicesProto) -> String {
    let mut out = String::new();
    for d in &list.devices {
        line(&mut out, 0, "device {");
        if !d.serial.is_empty() {
            line(&mut out, 1, &format!("serial: {}", quote(&d.serial)));
        }
        if d.state != 0 {
            line(&mut out, 1, &format!("state: {}", state_name(d.state)));
        }
        if !d.bus_address.is_empty() {
            line(
                &mut out,
                1,
                &format!("bus_address: {}", quote(&d.bus_address)),
            );
        }
        if !d.product.is_empty() {
            line(&mut out, 1, &format!("product: {}", quote(&d.product)));
        }
        if !d.model.is_empty() {
            line(&mut out, 1, &format!("model: {}", quote(&d.model)));
        }
        if !d.device.is_empty() {
            line(&mut out, 1, &format!("device: {}", quote(&d.device)));
        }
        if let Some(c) = connection_name(d.connection_type) {
            line(&mut out, 1, &format!("connection_type: {c}"));
        }
        if d.negotiated_speed != 0 {
            line(
                &mut out,
                1,
                &format!("negotiated_speed: {}", d.negotiated_speed),
            );
        }
        if d.max_speed != 0 {
            line(&mut out, 1, &format!("max_speed: {}", d.max_speed));
        }
        if d.transport_id != 0 {
            line(&mut out, 1, &format!("transport_id: {}", d.transport_id));
        }
        line(&mut out, 0, "}");
    }
    out
}

fn process_text(p: &ProcessEntry, out: &mut String) {
    line(out, 0, "process {");
    if p.pid != 0 {
        line(out, 1, &format!("pid: {}", p.pid));
    }
    if p.debuggable {
        line(out, 1, "debuggable: true");
    }
    if p.profileable {
        line(out, 1, "profileable: true");
    }
    if !p.architecture.is_empty() {
        line(out, 1, &format!("architecture: {}", quote(&p.architecture)));
    }
    if let Some(v) = p.user_id {
        line(out, 1, &format!("user_id: {v}"));
    }
    if let Some(v) = &p.process_name {
        line(out, 1, &format!("process_name: {}", quote(v)));
    }
    for name in &p.package_names {
        line(out, 1, &format!("package_names: {}", quote(name)));
    }
    if let Some(v) = p.waiting_for_debugger {
        line(out, 1, &format!("waiting_for_debugger: {v}"));
    }
    if let Some(v) = p.uid {
        line(out, 1, &format!("uid: {v}"));
    }
    line(out, 0, "}");
}

pub fn app_processes_text(apps: &AppProcesses) -> String {
    let mut out = String::new();
    for p in &apps.processes {
        process_text(p, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_status_text_matches_textformat_shape() {
        let s = ServerStatus {
            usb_backend: 1,
            mdns_backend: 2,
            version: "0.1.1".into(),
            os: "windows".into(),
            ..Default::default()
        };
        let text = server_status_text(&s);
        assert!(text.contains("usb_backend: NATIVE\n"));
        assert!(text.contains("version: \"0.1.1\"\n"));
    }
}
