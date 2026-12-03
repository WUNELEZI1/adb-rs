//! `adb pull <remote> <local>` (recursive: directories are pulled whole).

use std::path::Path;

use crate::error::Result;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::pull::pull_file;
use crate::protocol::sync::{FileStat, sync_list, sync_quit, sync_stat};

pub fn run(client: &mut AdbClient, serial: Option<&str>, remote: &str, local: &str) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();

    let stat = sync_stat(&mut stream, remote)?;
    let mut total = 0u64;
    pull_recursive(&mut stream, remote, Path::new(local), stat, &mut total)?;

    let _ = sync_quit(&mut stream);
    eprintln!("\npull {remote} -> {local} complete ({total} bytes)");
    Ok(())
}

fn pull_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    stat: FileStat,
    total: &mut u64,
) -> Result<()> {
    if stat.is_dir() {
        std::fs::create_dir_all(local)?;
        let entries = sync_list(stream, remote)?;
        for entry in &entries {
            let child_remote = format!("{}/{}", remote.trim_end_matches('/'), entry.name);
            let child_local = local.join(&entry.name);
            let child_stat = sync_stat(stream, &child_remote)?;
            pull_recursive(stream, &child_remote, &child_local, child_stat, total)?;
        }
    } else {
        if let Some(parent) = local.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        pull_file(stream, remote, local, |n| *total += n)?;
    }
    Ok(())
}
