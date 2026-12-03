//! `adb install <apk>` — push to /data/local/tmp then `pm install`.

use std::path::Path;

use crate::error::Result;
use tokio::io::AsyncReadExt;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::push::push_file;
use crate::protocol::shell::shell_service;

pub async fn run(client: &mut AdbClient, serial: Option<&str>, apk: &str) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    let apk_name = Path::new(apk)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "app.apk".into());
    let remote = format!("/data/local/tmp/{apk_name}");

    // 1) Push the APK.
    client.transport(&serial).await?;
    client.open_device_service("sync:").await?;
    let mut stream = client.take_stream();
    push_file(&mut stream, Path::new(apk), &remote, |_| {}).await?;
    drop(stream);

    // 2) Install via `pm install -r`. Needs a fresh client connection.
    let mut client2 = AdbClient::connect(false).await?;
    client2.transport(&serial).await?;
    client2
        .open_device_service(&shell_service(
            &format!("pm install -r {remote}"),
            None,
            None,
            None,
        ))
        .await?;
    let stream2 = client2.take_stream();
    let (mut cr, _cw) = stream2.into_split();
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match cr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    println!("{}", String::from_utf8_lossy(&out));
    Ok(())
}
