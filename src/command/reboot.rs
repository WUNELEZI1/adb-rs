//! `adb reboot [bootloader|recovery|fastboot]`

use anyhow::Result;
use tokio::io::AsyncReadExt;

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    mode: Option<&str>,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    let arg = match mode {
        Some("bootloader") => "bootloader",
        Some("recovery") => "recovery",
        Some("fastboot") => "fastboot",
        Some(other) => anyhow::bail!("unknown reboot target: {other}"),
        None => "",
    };
    client.transport(&serial).await?;
    client.open_device_service(&format!("reboot:{arg}")).await?;
    let mut stream = client.into_stream();
    let mut buf = [0u8; 256];
    let _ = stream.read(&mut buf).await;
    println!("reboot {arg} issued");
    Ok(())
}
