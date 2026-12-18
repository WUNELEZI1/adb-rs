//! `host:track-devices*` streams: initial device list plus one framed update on
//! every change (4 ASCII hex length prefix + payload, matching AOSP
//! `device_tracker_send`).

use std::io::Write;
use std::net::TcpStream;

use crate::device::DeviceManager;
use crate::device::state::{ConnectionKind, DeviceState};
use crate::error::Result;
use crate::protocol::host::{render_device_list, render_device_list_long};
use crate::protocol::proto::messages::{DeviceProto, DevicesProto};
use crate::protocol::proto::text::devices_text;
use crate::runtime::Notify;
use crate::server::packet::encode_local;

/// Output format of a device tracker stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerFormat {
    Short,
    Long,
    ProtoBinary,
    ProtoText,
}

/// Build the proto device list from managed devices.
pub fn devices_proto(manager: &DeviceManager) -> DevicesProto {
    let mut devices: Vec<_> = manager.list();
    devices.sort_by(|a, b| {
        let ka = match a.kind {
            ConnectionKind::Usb => 0,
            ConnectionKind::Tcp => 1,
        };
        let kb = match b.kind {
            ConnectionKind::Usb => 0,
            ConnectionKind::Tcp => 1,
        };
        (ka, &a.serial).cmp(&(kb, &b.serial))
    });
    let devices = devices
        .into_iter()
        .map(|d| {
            let info = d.connection.info();
            DeviceProto {
                serial: d.serial.clone(),
                state: match d.state {
                    DeviceState::Online => 8,
                    DeviceState::Offline => 6,
                    DeviceState::Unauthorized => 3,
                },
                bus_address: d.addr.map(|a| a.to_string()).unwrap_or_default(),
                product: info.product,
                model: info.model,
                device: info.device,
                connection_type: match d.kind {
                    ConnectionKind::Usb => 1,
                    ConnectionKind::Tcp => 2,
                },
                negotiated_speed: 0,
                max_speed: 0,
                transport_id: i64::from(d.transport_id),
            }
        })
        .collect();
    DevicesProto { devices }
}

fn payload(manager: &DeviceManager, format: TrackerFormat) -> Vec<u8> {
    match format {
        TrackerFormat::Short => render_device_list(manager).into_bytes(),
        TrackerFormat::Long => render_device_list_long(manager).into_bytes(),
        TrackerFormat::ProtoBinary => devices_proto(manager).encode(),
        TrackerFormat::ProtoText => devices_text(&devices_proto(manager)).into_bytes(),
    }
}

fn send_update(stream: &mut TcpStream, data: &[u8]) -> Result<()> {
    stream.write_all(&encode_local(data))?;
    stream.flush()?;
    Ok(())
}

/// Serve a tracker stream: `OKAY`, initial snapshot, then updates until the
/// client closes or the server shuts down.
pub fn run(
    mut stream: TcpStream,
    manager: &DeviceManager,
    shutdown: &Notify,
    format: TrackerFormat,
) -> Result<()> {
    stream.write_all(b"OKAY")?;
    stream.flush()?;
    let mut last = payload(manager, format);
    send_update(&mut stream, &last)?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(2)));
    loop {
        if shutdown.is_set() {
            break;
        }
        // Notice a client that disconnected between updates; otherwise this
        // task would linger until server shutdown.
        let mut probe = [0u8; 1];
        match stream.peek(&mut probe) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        let now = payload(manager, format);
        if now != last {
            if send_update(&mut stream, &now).is_err() {
                break;
            }
            last = now;
        }
    }
    Ok(())
}
