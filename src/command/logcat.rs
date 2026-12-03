//! `adb logcat` — stream device logs until interrupted.

use crate::error::Result;
use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub fn run(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service("shell:logcat -v threadtime")?;
    let stream = client.take_stream();
    let mut cr = stream;
    let mut stdout = std::io::stdout();
    let mut buf = [0u8; 8192];
    loop {
        match cr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                stdout.write_all(&buf[..n])?;
                stdout.flush()?;
            }
        }
    }
    Ok(())
}
