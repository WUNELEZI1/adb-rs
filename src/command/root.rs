//! `adb root` / `adb unroot`

use crate::error::Result;
use std::io::Read;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub fn run(client: &mut AdbClient, serial: Option<&str>, unroot: bool) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    let service = if unroot { "unroot:" } else { "root:" };
    client.open_device_service(service)?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 256];
    let mut out = Vec::new();
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    print!("{}", String::from_utf8_lossy(&out));
    Ok(())
}
