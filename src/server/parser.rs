//! Parser for `host:` service requests received from clients.

/// Which transport a `wait-for-*` request should wait on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitForKind {
    /// Any online device (USB or TCP).
    Any,
    /// A USB-connected device.
    Usb,
    /// A TCP-connected device.
    Local,
}

/// A parsed `host:` service request.
#[derive(Debug)]
pub enum HostService {
    Version,
    Devices,
    /// `host:devices-l` — long listing with a transport-kind column.
    DevicesLong,
    TrackDevices,
    /// `host:features` — the comma-separated capability string.
    Features,
    Connect(String),
    Disconnect(String),
    Kill,
    Transport(String),
    TransportUsb,
    TransportLocal,
    /// `host-serial:<serial>:<service>` — select a device and open a device
    /// service in a single round-trip.
    SerialService { serial: String, service: String },
    /// `host:wait-for-any` / `host:wait-for-usb` / `host:wait-for-local`.
    WaitFor(WaitForKind),
    /// `host:forward:<spec>` (spec may carry a `norebind:` prefix).
    Forward(String),
    /// `host:list-forward` — enumerate registered host forwards.
    ListForward,
    /// `host:forward:remove:<local-spec>` — remove one forward.
    ForwardRemove(String),
    /// `host:forward:remove-all` — remove every forward.
    ForwardRemoveAll,
    GetState(String),
    /// Identity probe: only `adb-rs` answers this. Lets the client confirm the
    /// daemon on port 5037 is ours and not a foreign `adb.exe`.
    Probe,
}

/// Parse a `host:` prefixed service string into a [`HostService`].
pub fn parse_host(service: &str) -> Option<HostService> {
    let s = service.strip_prefix("host:")?;
    Some(match s {
        "version" => HostService::Version,
        "devices" => HostService::Devices,
        "devices-l" => HostService::DevicesLong,
        "track-devices" => HostService::TrackDevices,
        "features" => HostService::Features,
        "kill" => HostService::Kill,
        "transport-usb" => HostService::TransportUsb,
        "transport-local" => HostService::TransportLocal,
        "wait-for-any" => HostService::WaitFor(WaitForKind::Any),
        "wait-for-usb" => HostService::WaitFor(WaitForKind::Usb),
        "wait-for-local" => HostService::WaitFor(WaitForKind::Local),
        _ => {
            if let Some(rest) = s.strip_prefix("transport:") {
                HostService::Transport(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("connect:") {
                HostService::Connect(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("disconnect") {
                HostService::Disconnect(rest.strip_prefix(':').unwrap_or("").to_string())
            } else if let Some(rest) = s.strip_prefix("forward:") {
                if rest == "remove-all" {
                    HostService::ForwardRemoveAll
                } else if let Some(r) = rest.strip_prefix("remove:") {
                    HostService::ForwardRemove(r.to_string())
                } else {
                    HostService::Forward(rest.to_string())
                }
            } else if s == "list-forward" {
                HostService::ListForward
            } else if let Some(rest) = s.strip_prefix("get-state:") {
                HostService::GetState(rest.to_string())
            } else if s == "adb-rs" {
                HostService::Probe
            } else if let Some(rest) = s.strip_prefix("serial:") {
                // `host-serial:<serial>:<service>` (serial may itself contain
                // ':'). Split at the *last* ':' so a TCP serial like
                // `192.168.0.1:5555` is preserved intact.
                let idx = rest.rfind(':')?;
                let serial = rest[..idx].to_string();
                let svc = rest[idx + 1..].to_string();
                if serial.is_empty() || svc.is_empty() {
                    return None;
                }
                HostService::SerialService { serial, service: svc }
            } else {
                return None;
            }
        }
    })
}
