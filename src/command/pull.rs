//! `adb pull <remote> <local>` (recursive: directories are pulled whole).

use std::path::Path;

use anyhow::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::pull::pull_file;
use crate::protocol::sync::{FileStat, sync_list, sync_quit, sync_stat};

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

    let stat = sync_stat(&mut stream, remote).await?;
    let mut total = 0u64;
    pull_recursive(&mut stream, remote, Path::new(local), stat, &mut total).await?;

    let _ = sync_quit(&mut stream).await;
    eprintln!("\npull {remote} -> {local} complete ({total} bytes)");
    Ok(())
}

async fn pull_recursive<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    stat: FileStat,
    total: &mut u64,
) -> Result<()> {
    if stat.is_dir() {
        tokio::fs::create_dir_all(local).await?;
        let entries = sync_list(stream, remote).await?;
        for entry in &entries {
            let child_remote = format!("{}/{}", remote.trim_end_matches('/'), entry.name);
            let child_local = local.join(&entry.name);
            let child_stat = sync_stat(stream, &child_remote).await?;
            Box::pin(pull_recursive(
                stream,
                &child_remote,
                &child_local,
                child_stat,
                total,
            ))
            .await?;
        }
    } else {
        if let Some(parent) = local.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await?;
            }
        }
        pull_file(stream, remote, local, |n| *total += n).await?;
    }
    Ok(())
}
