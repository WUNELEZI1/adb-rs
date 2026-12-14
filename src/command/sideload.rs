//! `adb sideload <file>` — stream an OTA package to a device in sideload mode.

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::command::drain_stream;
use crate::command::resolve_serial;
use crate::error::{Context, Result};

pub fn run(client: &mut AdbClient, serial: Option<&str>, file: &str) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let mut f = std::fs::File::open(file).with_context(|| format!("open {file}"))?;
    client.transport(&s)?;
    client.open_device_service("sideload:")?;
    let mut stream = client.take_stream();

    // When the device is not in sideload mode, adbd closes or answers FAIL immediately. Peek
    // once with a timeout: EOF/FAIL is an error, while a timeout means the device is receiving data.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
    let mut head = [0u8; 4];
    match stream.read(&mut head) {
        Ok(0) => {
            crate::bail!("sideload connection failed: closed (device is not in sideload mode)")
        }
        Ok(n) => {
            let mut msg = head[..n].to_vec();
            let mut rest = [0u8; 256];
            if let Ok(k) = stream.read(&mut rest) {
                msg.extend_from_slice(&rest[..k]);
            }
            crate::bail!(
                "sideload connection failed: {}",
                String::from_utf8_lossy(&msg).trim()
            )
        }
        Err(_) => {}
    }
    let _ = stream.set_read_timeout(None);

    let mut buf = vec![0u8; 65536];
    let mut total = 0u64;
    let mut last_report = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n]).context("sideload write")?;
        total += n as u64;
        if total - last_report >= 4 * 1024 * 1024 {
            eprint!("\rsideload {total} bytes");
            last_report = total;
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let out = drain_stream(stream);
    eprintln!(
        "\n{}",
        crate::log::green(&format!("✓ sideload complete ({total} bytes)"))
    );
    let text = String::from_utf8_lossy(&out);
    if !text.trim().is_empty() {
        print!("{text}");
    }
    Ok(())
}
