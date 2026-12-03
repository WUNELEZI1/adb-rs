//! `adb logcat` — stream device logs until interrupted.

use crate::error::Result;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::client::AdbClient;
use crate::command::resolve_serial;

pub async fn run(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client
        .open_device_service("shell:logcat -v threadtime")
        .await?;
    let stream = client.take_stream();
    let (mut cr, _cw) = stream.into_split();
    let mut stdout = tokio::io::stdout();
    let mut buf = [0u8; 8192];
    loop {
        match cr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                stdout.write_all(&buf[..n]).await?;
                stdout.flush().await?;
            }
        }
    }
    Ok(())
}
