//! `adb pull [-a] <remote>... <local>`
//!
//! Recursive directory pull; `-a` writes the remote mtime back locally (official `adb pull -a`).

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::client::AdbClient;
use crate::command::push::SyncCaps;
use crate::command::resolve_serial;
use crate::error::Result;
use crate::progress::{Elapsed, Transfer};
use crate::protocol::pull::{pull_file, pull_file_v2, pull_file_v2_lz4};
use crate::protocol::sync::{FileStat, sync_quit};

#[derive(Debug, Default, Clone, Copy)]
pub struct PullOpts {
    /// `-a`: preserve file timestamps.
    pub preserve_times: bool,
    /// Negotiate LZ4 compression on `sendrecv_v2` when the device advertises it.
    pub compress: bool,
}

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    remotes: &[String],
    local: &str,
    opts: PullOpts,
) -> Result<()> {
    if remotes.is_empty() {
        crate::bail!("pull requires at least one remote path");
    }
    let timer = Elapsed::start("pull").silent();
    let serial = resolve_serial(client, serial)?;
    let caps = SyncCaps::from_features(&client.device_features(&serial));
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();

    let local_path = Path::new(local);
    let into_dir = local.ends_with('/') || remotes.len() > 1 || local_path.is_dir();

    let mut transfer = Transfer::new("pull");
    for remote in remotes {
        let stat = caps.stat(&mut stream, remote)?;
        let target = if into_dir {
            let base = remote
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or(remote);
            local_path.join(base)
        } else {
            local_path.to_path_buf()
        };
        pull_recursive(
            &mut stream,
            remote,
            &target,
            stat,
            opts,
            caps,
            &mut transfer,
        )?;
    }

    let _ = sync_quit(&mut stream);
    eprintln!(
        "
{}",
        crate::log::green(&format!(
            "✓ {} path(s) pulled, {total} bytes, {elapsed}",
            remotes.len(),
            total = transfer.total(),
            elapsed = crate::progress::human_duration(timer.elapsed())
        ))
    );
    );
    eprintln!("\n{}", crate::log::green(&format!("✓ {line}")));
    Ok(())
}

fn pull_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    stat: FileStat,
    opts: PullOpts,
    caps: SyncCaps,
    transfer: &mut Transfer,
) -> Result<()> {
    if stat.is_dir() {
        std::fs::create_dir_all(local)?;
        let entries = caps.list(stream, remote)?;
        for entry in entries.iter().filter(|e| e.name != "." && e.name != "..") {
            let child_remote = format!("{}/{}", remote.trim_end_matches('/'), entry.name);
            let child_local = local.join(&entry.name);
            // DENT2 from ls_v2 already carries mode/size/mtime, saving one STAT round-trip;
            // v1 DENT has no size/mtime, so a separate STAT is still required.
            let child_stat = if caps.ls_v2 {
                entry.as_stat()
            } else {
                caps.stat(stream, &child_remote)?
            };
            pull_recursive(
                stream,
                &child_remote,
                &child_local,
                child_stat,
                opts,
                caps,
                transfer,
            )?;
        }
    } else {
        if let Some(parent) = local.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let on_progress = |n: u64| transfer.advance(n);
        if caps.sendrecv_v2 && stat.size > 64 * 1024 {
            if opts.compress && caps.sendrecv_v2_lz4 {
                pull_file_v2_lz4(stream, remote, local, on_progress)?;
            } else {
                pull_file_v2(stream, remote, local, on_progress)?;
            }
        } else {
            pull_file(stream, remote, local, on_progress)?;
        }
        if opts.preserve_times && stat.mtime > 0 {
            set_mtime(local, stat.mtime);
        }
    }
    Ok(())
}

/// Set the local file mtime to the remote value (`-a`). Failures are ignored:
/// some filesystems (FAT, certain network shares) cannot set timestamps.
fn set_mtime(path: &Path, secs: u64) {
    let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) else {
        return;
    };
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    let times = std::fs::FileTimes::new().set_modified(t);
    let _ = f.set_times(times);
}
