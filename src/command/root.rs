//! `adb root` / `adb unroot`

use crate::error::Result;
use tokio::io::AsyncReadExt;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(client: &mut AdbClient, serial: Option<&str>, unroot: bool) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    let service = if unroot { "unroot:" } else { "root:" };
    client.open_device_service(service).await?;
    let mut stream = client.take_stream();
    let mut buf = [0u8; 256];
    let mut out = Vec::new();
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    print!("{}", String::from_utf8_lossy(&out));
    Ok(())
}
