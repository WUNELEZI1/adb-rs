//! `adb-rs screencap [file]` — capture the device screen via
//! `exec:screencap -p` and write the raw PNG bytes to a local file (default
//! `screencap-<unix-ts>.png`).

use crate::error::{Context, Result};
use std::fs::File;
use std::io::{Read, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub fn run(client: &mut AdbClient, serial: Option<&str>, out: Option<&str>) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service("exec:screencap -p")?;
    let mut stream = client.take_stream();

    let path = match out {
        Some(p) => p.to_string(),
        None => format!(
            "screencap-{}.png",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        ),
    };
    let mut file = File::create(&path).context("create output file")?;
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                file.write_all(&buf[..n])?;
                total += n as u64;
            }
        }
    }
    file.flush()?;
    println!("saved {total} bytes to {path}");
    Ok(())
}
