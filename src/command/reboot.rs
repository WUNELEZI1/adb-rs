//! `adb reboot [bootloader|recovery|fastboot]`

use crate::error::Result;
use std::io::Read;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub fn run(client: &mut AdbClient, serial: Option<&str>, mode: Option<&str>) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    let arg = match mode {
        Some("bootloader") => "bootloader",
        Some("recovery") => "recovery",
        Some("fastboot") => "fastboot",
        Some(other) => crate::bail!("unknown reboot target: {other}"),
        None => "",
    };
    client.transport(&serial)?;
    client.open_device_service(&format!("reboot:{arg}"))?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 256];
    let _ = stream.read(&mut buf);
    println!("reboot {arg} issued");
    Ok(())
}
