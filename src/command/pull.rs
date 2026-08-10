//! `adb pull <remote> <local>`

use std::path::Path;

use anyhow::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::pull::pull_file;

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    remote: &str,
    local: &str,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service("sync:").await?;
    let mut stream = client.into_stream();
    let local_path = Path::new(local);

    let mut total = 0u64;
    pull_file(&mut stream, remote, local_path, |n| {
        total += n;
        eprint!("\rpull: {total} bytes");
    })
    .await?;
    eprintln!("\npull {remote} -> {local} complete ({total} bytes)");
    Ok(())
}
