//! Parser for `host:` service requests received from clients.

use crate::server::tracker::TrackerFormat;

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
    TrackDevices(TrackerFormat),
    /// `host:features` — the comma-separated capability string.
    Features,
    /// `host:host-features` — capabilities of the host tool itself.
    HostFeatures,
    /// `host:server-status` — `AdbServerStatus` protobuf.
    ServerStatus,
    Connect(String),
    Disconnect(String),
    Kill,
    Transport(String),
    TransportUsb,
    TransportLocal,
    /// `host-serial:<serial>:<service>` — select a device and open a device
    /// service in a single round-trip.
    SerialService {
        serial: String,
        service: String,
    },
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
    /// `host:device-features:<serial>` -- features the device declared in its CNXN banner.
    DeviceFeatures(String),
    /// `host:get-devpath:<serial>` -- transport path (TCP devices have none; returns unknown).
    GetDevPath(String),
    /// `host:usb` -- make the device restart adbd and listen on USB.
    Usb,
    /// `host:reconnect[:device|offline]` -- drop the transport to trigger a reconnect.
    Reconnect(String),
    /// `host:attach` -- re-enumerate and attach a USB device.
    Attach,
    /// `host:detach` -- release the current USB device.
    Detach,
    /// Identity probe: only `adb-rs` answers this. Lets the client confirm the
    /// daemon on port 5037 is ours and not a foreign `adb.exe`.
    Probe,
}

/// Parse a `host:` prefixed service string into a [`HostService`].
pub fn parse_host(service: &str) -> Option<HostService> {
    // The official client uses `host-serial:<serial>:<service>` (hyphen, not `host:serial:`).
    if let Some(rest) = service.strip_prefix("host-serial:") {
        return parse_serial_form(rest);
    }
    let s = service.strip_prefix("host:")?;
    Some(match s {
        "version" => HostService::Version,
        "devices" => HostService::Devices,
        "devices-l" => HostService::DevicesLong,
        "track-devices" => HostService::TrackDevices(TrackerFormat::Short),
        "track-devices-l" => HostService::TrackDevices(TrackerFormat::Long),
        "track-devices-proto-binary" => HostService::TrackDevices(TrackerFormat::ProtoBinary),
        "track-devices-proto-text" => HostService::TrackDevices(TrackerFormat::ProtoText),
        "features" => HostService::Features,
        "host-features" => HostService::HostFeatures,
        "server-status" => HostService::ServerStatus,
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
            } else if let Some(rest) = s.strip_prefix("device-features:") {
                HostService::DeviceFeatures(rest.to_string())
            } else if let Some(rest) = s.strip_prefix("get-devpath:") {
                HostService::GetDevPath(rest.to_string())
            } else if s == "usb" || s == "usb:" {
                HostService::Usb
            } else if let Some(rest) = s.strip_prefix("reconnect") {
                HostService::Reconnect(rest.strip_prefix(':').unwrap_or("").to_string())
            } else if s == "attach" {
                HostService::Attach
            } else if s == "detach" {
                HostService::Detach
            } else if s == "adb-rs" {
                HostService::Probe
            } else {
                return parse_serial_form(s.strip_prefix("serial:")?);
            }
        }
    })
}

/// Split `host-serial:<serial>:<service>` into serial and service.
///
/// A TCP serial is itself `<ip>:<port>` and the service may also contain ':' (e.g.
/// `shell:echo a:b`), so we cannot split blindly: if the first two segments look like `host:port`
/// (second is numeric), treat them as the serial; otherwise split at the first ':'.
fn parse_serial_form(rest: &str) -> Option<HostService> {
    let (serial, svc) = {
        let mut it = rest.splitn(3, ':');
        let first = it.next()?;
        let second = it.next()?;
        let tail = it.next().unwrap_or("");
        if !first.is_empty() && second.parse::<u16>().is_ok() && !tail.is_empty() {
            (format!("{first}:{second}"), tail.to_string())
        } else {
            let idx = rest.find(':')?;
            let serial = rest[..idx].to_string();
            let svc = rest[idx + 1..].to_string();
            if serial.is_empty() || svc.is_empty() {
                return None;
            }
            (serial, svc)
        }
    };
    Some(HostService::SerialService {
        serial,
        service: svc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_serial_splits_tcp_serial_and_colon_service() {
        // TCP serial (ip:port) + a service containing ':' must split correctly.
        match parse_host("host:serial:192.168.1.5:5555:shell:echo a:b") {
            Some(HostService::SerialService { serial, service }) => {
                assert_eq!(serial, "192.168.1.5:5555");
                assert_eq!(service, "shell:echo a:b");
            }
            other => panic!("unexpected parse: {other:?}"),
        }
    }

    #[test]
    fn host_serial_splits_plain_serial() {
        match parse_host("host:serial:emulator-5554:shell:ls") {
            Some(HostService::SerialService { serial, service }) => {
                assert_eq!(serial, "emulator-5554");
                assert_eq!(service, "shell:ls");
            }
            other => panic!("unexpected parse: {other:?}"),
        }
    }

    #[test]
    fn host_serial_rejects_empty_parts() {
        assert!(parse_host("host:serial::shell:ls").is_none());
        assert!(parse_host("host:serial:abc:").is_none());
    }
}
