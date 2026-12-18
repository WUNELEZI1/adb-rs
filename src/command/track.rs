//! `server-status`, `track-devices` and `track-app` (binary protobuf consumers).
//!
//! All three speak the protobuf messages in `protocol::proto`: server-status
//! is a one-shot host reply, track-devices streams `Devices` frames from the
//! local server, and track-app streams `AppProcesses` frames from the device
//! (`track_app` + `app_info` features).

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::Result;
use crate::protocol::proto::messages::{AppProcesses, ServerStatus};
use crate::protocol::proto::text::{app_processes_text, server_status_text};

/// Output selection for `track-devices`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackDevicesFormat {
    Plain,
    Long,
    ProtoText,
    ProtoBinary,
}

/// `adb server-status`: decode and print `AdbServerStatus` as text proto.
pub fn server_status(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:server-status")?;
    let status = ServerStatus::decode(&data)?;
    print!("{}", server_status_text(&status));
    Ok(())
}

/// `adb track-devices [-l] [--proto-text|--proto-binary]`.
pub fn track_devices(client: &mut AdbClient, format: TrackDevicesFormat) -> Result<()> {
    let service = match format {
        TrackDevicesFormat::Plain => "host:track-devices",
        TrackDevicesFormat::Long => "host:track-devices-l",
        TrackDevicesFormat::ProtoText => "host:track-devices-proto-text",
        TrackDevicesFormat::ProtoBinary => "host:track-devices-proto-binary",
    };
    let mut stream = client.open_host_stream(service)?;
    if format == TrackDevicesFormat::ProtoBinary {
        // AOSP dumps the raw stream bytes (including the 4-hex frame prefixes).
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    std::io::stdout().write_all(&buf[..n])?;
                    std::io::stdout().flush()?;
                }
            }
        }
        return Ok(());
    }
    loop {
        let Some(frame) = read_tracker_frame(&mut stream)? else {
            break;
        };
        let text = String::from_utf8_lossy(&frame);
        print!("{text}");
        std::io::stdout().flush()?;
    }
    Ok(())
}

/// Read one 4-hex-length-prefixed tracker frame. `None` on clean EOF.
pub fn read_tracker_frame<R: Read>(stream: &mut R) -> Result<Option<Vec<u8>>> {
    let mut head = [0u8; 4];
    let mut got = 0;
    while got < 4 {
        let n = stream.read(&mut head[got..])?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            crate::bail!("track-devices: truncated frame header");
        }
        got += n;
    }
    let text = std::str::from_utf8(&head)
        .map_err(|_| crate::anyhow!("track-devices: bad frame length prefix"))?;
    let len = usize::from_str_radix(text, 16)
        .map_err(|_| crate::anyhow!("track-devices: bad frame length prefix {text:?}"))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok(Some(payload))
}

/// `adb track-app [--proto-binary|--proto-text]`.
///
/// The device's `track-app` service pushes a new `AppProcesses` message (4-hex
/// length prefix + protobuf) whenever debuggable/profileable processes change.
pub fn track_app(client: &mut AdbClient, serial: Option<&str>, binary: bool) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    if !client
        .device_features(&serial)
        .iter()
        .any(|f| f == "track_app")
    {
        crate::bail!("track-app is not supported by the device");
    }
    client.transport(&serial)?;
    client.open_device_service("track-app")?;
    let mut stream = client.take_stream();
    if binary {
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    std::io::stdout().write_all(&buf[..n])?;
                    std::io::stdout().flush()?;
                }
            }
        }
        return Ok(());
    }
    loop {
        let mut head = [0u8; 4];
        let mut got = 0;
        while got < 4 {
            let n = stream.read(&mut head[got..])?;
            if n == 0 {
                return Ok(());
            }
            got += n;
        }
        let text = std::str::from_utf8(&head)
            .map_err(|_| crate::anyhow!("track-app: bad frame length prefix"))?;
        let len = usize::from_str_radix(text, 16)
            .map_err(|_| crate::anyhow!("track-app: bad frame length prefix {text:?}"))?;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload)?;
        let apps = AppProcesses::decode(&payload)?;
        println!("Process count: {}", apps.processes.len());
        print!("{}", app_processes_text(&apps));
        std::io::stdout().flush()?;
    }
}
