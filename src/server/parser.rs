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
    /// `host:device-features:<serial>` — 设备在 CNXN banner 里声明的特性。
    DeviceFeatures(String),
    /// `host:get-devpath:<serial>` — 传输路径（TCP 设备无路径，返回 unknown）。
    GetDevPath(String),
    /// `host:usb` — 让设备重启 adbd 并监听 USB。
    Usb,
    /// `host:reconnect[:device|offline]` — 断开传输以触发重连。
    Reconnect(String),
    /// `host:attach` — 重新枚举并接管 USB 设备。
    Attach,
    /// `host:detach` — 释放当前 USB 设备。
    Detach,
    /// Identity probe: only `adb-rs` answers this. Lets the client confirm the
    /// daemon on port 5037 is ours and not a foreign `adb.exe`.
    Probe,
}

/// Parse a `host:` prefixed service string into a [`HostService`].
pub fn parse_host(service: &str) -> Option<HostService> {
    // 官方客户端用 `host-serial:<serial>:<service>`（连字符，不是 `host:serial:`）。
    if let Some(rest) = service.strip_prefix("host-serial:") {
        return parse_serial_form(rest);
    }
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

/// 解析 `host-serial:<serial>:<service>` 的串号与服务部分。
///
/// TCP 设备的串号本身就是 `<ip>:<port>`，服务里也可能带 ':'（如
/// `shell:echo a:b`），因此不能盲切：若前两段形如 `host:port`（第二段是
/// 数字端口），就把它们整体当串号；否则在第一个 ':' 处切分。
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
