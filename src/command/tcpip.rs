//! `adb-rs tcpip <port>` — restart adbd listening on TCP.
//!
//! Opens the `tcpip:<port>` device service and prints adbd's reply (e.g.
//! `restarting in TCP mode port: 5555`).

use crate::error::Result;
use std::io::Read;
use std::io::Write;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub fn run(client: &mut AdbClient, serial: Option<&str>, port: u16) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service(&format!("tcpip:{port}"))?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 4096];
    let n = stream.read(&mut buf).unwrap_or(0);
    print!("{}", String::from_utf8_lossy(&buf[..n]));
    let _ = std::io::stdout().flush();
    Ok(())
}
