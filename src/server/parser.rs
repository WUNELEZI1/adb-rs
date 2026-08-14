//! Parser for `host:` service requests received from clients.

/// A parsed `host:` service request.
#[derive(Debug)]
pub enum HostService {
    Version,
    Devices,
    TrackDevices,
    Connect(String),
    Disconnect(String),
    Kill,
    Transport(String),
    TransportUsb,
    TransportLocal,
    Forward(String),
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
        "devices" | "devices-l" => HostService::Devices,
        "track-devices" => HostService::TrackDevices,
        "kill" => HostService::Kill,
        "transport-usb" => HostService::TransportUsb,
        "transport-local" => HostService::TransportLocal,
        _ => {
            if let Some(rest) = s.strip_prefix("transport:") {
                HostService::Transport(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("connect:") {
                HostService::Connect(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("disconnect") {
                HostService::Disconnect(rest.strip_prefix(':').unwrap_or("").to_string())
            } else if let Some(rest) = s.strip_prefix("forward:") {
                HostService::Forward(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("get-state:") {
                HostService::GetState(rest.to_string())
            } else if s == "adb-rs" {
                HostService::Probe
            } else {
                return None;
            }
        }
    })
}
