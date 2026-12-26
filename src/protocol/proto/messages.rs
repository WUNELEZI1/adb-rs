//! Hand-written protobuf messages matching AOSP's `proto/*.proto`.

use crate::error::Result;
use crate::protocol::proto::wire::{self, Reader, Value};

/// `adb.proto.AdbServerStatus` (`proto/adb_host.proto`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStatus {
    /// 0 UNKNOWN_USB, 1 NATIVE, 2 LIBUSB.
    pub usb_backend: u32,
    pub usb_backend_forced: bool,
    /// 0 UNKNOWN_MDNS, 1 BONJOUR, 2 OPENSCREEN.
    pub mdns_backend: u32,
    pub mdns_backend_forced: bool,
    pub version: String,
    pub build: String,
    pub executable_absolute_path: String,
    pub log_absolute_path: String,
    pub os: String,
    pub trace_level: Option<String>,
    pub burst_mode: Option<bool>,
    pub mdns_enabled: Option<bool>,
}

impl ServerStatus {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        if self.usb_backend != 0 {
            wire::put_uint(&mut out, 1, u64::from(self.usb_backend));
        }
        wire::put_bool(&mut out, 2, self.usb_backend_forced);
        if self.mdns_backend != 0 {
            wire::put_uint(&mut out, 3, u64::from(self.mdns_backend));
        }
        wire::put_bool(&mut out, 4, self.mdns_backend_forced);
        wire::put_str(&mut out, 5, &self.version);
        wire::put_str(&mut out, 6, &self.build);
        wire::put_str(&mut out, 7, &self.executable_absolute_path);
        wire::put_str(&mut out, 8, &self.log_absolute_path);
        wire::put_str(&mut out, 9, &self.os);
        wire::put_opt_str(&mut out, 10, self.trace_level.as_deref());
        wire::put_opt_bool(&mut out, 11, self.burst_mode);
        wire::put_opt_bool(&mut out, 12, self.mdns_enabled);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut s = Self::default();
        let mut r = Reader::new(data);
        while let Some((field, value)) = r.next_field()? {
            match (field, value) {
                (1, Value::Varint(v)) => s.usb_backend = v as u32,
                (2, Value::Varint(v)) => s.usb_backend_forced = v != 0,
                (3, Value::Varint(v)) => s.mdns_backend = v as u32,
                (4, Value::Varint(v)) => s.mdns_backend_forced = v != 0,
                (5, Value::Bytes(b)) => s.version = wire::as_str(b),
                (6, Value::Bytes(b)) => s.build = wire::as_str(b),
                (7, Value::Bytes(b)) => s.executable_absolute_path = wire::as_str(b),
                (8, Value::Bytes(b)) => s.log_absolute_path = wire::as_str(b),
                (9, Value::Bytes(b)) => s.os = wire::as_str(b),
                (10, Value::Bytes(b)) => s.trace_level = Some(wire::as_str(b)),
                (11, Value::Varint(v)) => s.burst_mode = Some(v != 0),
                (12, Value::Varint(v)) => s.mdns_enabled = Some(v != 0),
                _ => {}
            }
        }
        Ok(s)
    }
}

/// `adb.proto.Device`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceProto {
    pub serial: String,
    /// 0 ANY, 2 AUTHORIZING, 3 UNAUTHORIZED, 6 OFFLINE, 8 DEVICE, ...
    pub state: u32,
    pub bus_address: String,
    pub product: String,
    pub model: String,
    pub device: String,
    /// 0 UNKNOWN, 1 USB, 2 SOCKET.
    pub connection_type: u32,
    pub negotiated_speed: i64,
    pub max_speed: i64,
    pub transport_id: i64,
}

/// `adb.proto.Devices`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DevicesProto {
    pub devices: Vec<DeviceProto>,
}

impl DevicesProto {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for d in &self.devices {
            wire::put_bytes(&mut out, 1, &encode_device(d));
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut out = Self::default();
        let mut r = Reader::new(data);
        while let Some((field, value)) = r.next_field()? {
            if let (1, Value::Bytes(b)) = (field, value) {
                out.devices.push(decode_device(b)?);
            }
        }
        Ok(out)
    }
}

fn encode_device(d: &DeviceProto) -> Vec<u8> {
    let mut out = Vec::new();
    wire::put_str(&mut out, 1, &d.serial);
    if d.state != 0 {
        wire::put_uint(&mut out, 2, u64::from(d.state));
    }
    wire::put_str(&mut out, 3, &d.bus_address);
    wire::put_str(&mut out, 4, &d.product);
    wire::put_str(&mut out, 5, &d.model);
    wire::put_str(&mut out, 6, &d.device);
    if d.connection_type != 0 {
        wire::put_uint(&mut out, 7, u64::from(d.connection_type));
    }
    if d.negotiated_speed != 0 {
        wire::put_uint(&mut out, 8, d.negotiated_speed as u64);
    }
    if d.max_speed != 0 {
        wire::put_uint(&mut out, 9, d.max_speed as u64);
    }
    if d.transport_id != 0 {
        wire::put_uint(&mut out, 10, d.transport_id as u64);
    }
    out
}

fn decode_device(data: &[u8]) -> Result<DeviceProto> {
    let mut d = DeviceProto::default();
    let mut r = Reader::new(data);
    while let Some((field, value)) = r.next_field()? {
        match (field, value) {
            (1, Value::Bytes(b)) => d.serial = wire::as_str(b),
            (2, Value::Varint(v)) => d.state = v as u32,
            (3, Value::Bytes(b)) => d.bus_address = wire::as_str(b),
            (4, Value::Bytes(b)) => d.product = wire::as_str(b),
            (5, Value::Bytes(b)) => d.model = wire::as_str(b),
            (6, Value::Bytes(b)) => d.device = wire::as_str(b),
            (7, Value::Varint(v)) => d.connection_type = v as u32,
            (8, Value::Varint(v)) => d.negotiated_speed = v as i64,
            (9, Value::Varint(v)) => d.max_speed = v as i64,
            (10, Value::Varint(v)) => d.transport_id = v as i64,
            _ => {}
        }
    }
    Ok(d)
}

/// `adb.proto.ProcessEntry` (`proto/app_processes.proto`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessEntry {
    pub pid: i64,
    pub debuggable: bool,
    pub profileable: bool,
    pub architecture: String,
    pub user_id: Option<i64>,
    pub process_name: Option<String>,
    pub package_names: Vec<String>,
    pub waiting_for_debugger: Option<bool>,
    pub uid: Option<i64>,
}

/// `adb.proto.AppProcesses`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppProcesses {
    pub processes: Vec<ProcessEntry>,
}

impl AppProcesses {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for p in &self.processes {
            wire::put_bytes(&mut out, 1, &encode_process(p));
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut out = Self::default();
        let mut r = Reader::new(data);
        while let Some((field, value)) = r.next_field()? {
            if let (1, Value::Bytes(b)) = (field, value) {
                out.processes.push(decode_process(b)?);
            }
        }
        Ok(out)
    }
}

fn encode_process(p: &ProcessEntry) -> Vec<u8> {
    let mut out = Vec::new();
    if p.pid != 0 {
        wire::put_uint(&mut out, 1, p.pid as u64);
    }
    wire::put_bool(&mut out, 2, p.debuggable);
    wire::put_bool(&mut out, 3, p.profileable);
    wire::put_str(&mut out, 4, &p.architecture);
    wire::put_opt_int(&mut out, 5, p.user_id);
    wire::put_opt_str(&mut out, 6, p.process_name.as_deref());
    for name in &p.package_names {
        wire::put_bytes(&mut out, 7, name.as_bytes());
    }
    wire::put_opt_bool(&mut out, 8, p.waiting_for_debugger);
    wire::put_opt_int(&mut out, 9, p.uid);
    out
}

fn decode_process(data: &[u8]) -> Result<ProcessEntry> {
    let mut p = ProcessEntry::default();
    let mut r = Reader::new(data);
    while let Some((field, value)) = r.next_field()? {
        match (field, value) {
            (1, Value::Varint(v)) => p.pid = v as i64,
            (2, Value::Varint(v)) => p.debuggable = v != 0,
            (3, Value::Varint(v)) => p.profileable = v != 0,
            (4, Value::Bytes(b)) => p.architecture = wire::as_str(b),
            (5, Value::Varint(v)) => p.user_id = Some(v as i64),
            (6, Value::Bytes(b)) => p.process_name = Some(wire::as_str(b)),
            (7, Value::Bytes(b)) => p.package_names.push(wire::as_str(b)),
            (8, Value::Varint(v)) => p.waiting_for_debugger = Some(v != 0),
            (9, Value::Varint(v)) => p.uid = Some(v as i64),
            _ => {}
        }
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_processes_roundtrip_with_app_info_fields() {
        let msg = AppProcesses {
            processes: vec![ProcessEntry {
                pid: 42,
                debuggable: true,
                profileable: true,
                architecture: "arm64".into(),
                user_id: Some(10123),
                process_name: Some("com.example".into()),
                package_names: vec!["com.example".into(), "com.example.chrome".into()],
                waiting_for_debugger: Some(false),
                uid: Some(10123),
            }],
        };
        let bytes = msg.encode();
        assert_eq!(AppProcesses::decode(&bytes).unwrap(), msg);
    }

    #[test]
    fn server_status_roundtrip() {
        let s = ServerStatus {
            usb_backend: 1,
            mdns_backend: 2,
            version: "1.2.3".into(),
            os: "windows".into(),
            burst_mode: Some(false),
            ..Default::default()
        };
        assert_eq!(ServerStatus::decode(&s.encode()).unwrap(), s);
    }

    #[test]
    fn malformed_protobuf_never_panics() {
        let mut state = 0x9E37_79B9u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for len in 0..96usize {
            for _ in 0..8 {
                let bytes: Vec<u8> = (0..len).map(|_| (next() & 0xFF) as u8).collect();
                let _ = AppProcesses::decode(&bytes);
                let _ = ServerStatus::decode(&bytes);
            }
        }
    }

    #[test]
    fn truncated_protobuf_is_rejected() {
        let good = AppProcesses {
            processes: vec![ProcessEntry {
                pid: 7,
                debuggable: true,
                profileable: false,
                architecture: "arm64".into(),
                user_id: None,
                process_name: None,
                package_names: vec![],
                waiting_for_debugger: None,
                uid: None,
            }],
        }
        .encode();
        for cut in 1..good.len() {
            let _ = AppProcesses::decode(&good[..cut]);
        }
        assert!(AppProcesses::decode(&good[..good.len() - 1]).is_err());
    }
}
