//! `adb-rs ls [-l] [-R] <remote>` — list a device directory via the `sync:`
//! LIST protocol.

use anyhow::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::sync::{sync_list, sync_quit};

#[derive(Default)]
pub struct LsOpts {
    /// Long format: show mode, size, and mtime.
    pub long: bool,
    /// Recurse into subdirectories.
    pub recursive: bool,
}

pub async fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    remote: &str,
    opts: LsOpts,
) -> Result<()> {
    let serial = resolve_serial(client, serial).await?;
    client.transport(&serial).await?;
    client.open_device_service("sync:").await?;
    let mut stream = client.into_stream();
    list_recursive(&mut stream, remote, &opts, 0).await?;
    let _ = sync_quit(&mut stream).await;
    Ok(())
}

async fn list_recursive<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    stream: &mut S,
    path: &str,
    opts: &LsOpts,
    depth: usize,
) -> Result<()> {
    let entries = sync_list(stream, path).await?;
    for entry in &entries {
        let child = format!("{}/{}", path.trim_end_matches('/'), entry.name);
        if opts.long {
            println!(
                "{:o}\t{:>12}\t{:>12}\t{}",
                entry.mode,
                entry.size,
                entry.mtime,
                entry.name
            );
        } else {
            let _ = depth;
            println!("{}", entry.name);
        }
        if opts.recursive && entry.is_dir() {
            println!("{}:", child);
            Box::pin(list_recursive(stream, &child, opts, depth + 1)).await?;
        }
    }
    Ok(())
}
