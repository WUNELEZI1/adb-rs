//! `adb push <local> <remote>`

use std::path::Path;

use anyhow::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::push::push_file;

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    local: &str,
    remote: &str,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service("sync:").await?;
    let mut stream = client.into_stream();

    let local_path = Path::new(local);
    let file_name = local_path
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| local.to_string());
    let remote = if remote.ends_with('/') {
        format!("{remote}{file_name}")
    } else {
        remote.to_string()
    };

    let mut total = 0u64;
    push_file(&mut stream, local_path, &remote, |n| {
        total += n;
        eprint!("\rpush: {total} bytes");
    })
    .await?;
    eprintln!("\npush {local} -> {remote} complete ({total} bytes)");
    Ok(())
}
