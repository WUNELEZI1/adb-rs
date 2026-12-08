//! `adb pull [-a] <remote>... <local>`
//!
//! 目录递归拉取；`-a` 把远端文件的 mtime 写回本地（官方 `adb pull -a`）。

use std::path::Path;
use std::time::{Duration, SystemTime};

use crate::client::AdbClient;
use crate::command::push::SyncCaps;
use crate::command::resolve_serial;
use crate::error::Result;
use crate::protocol::pull::{pull_file, pull_file_v2};
use crate::protocol::sync::{FileStat, sync_quit};

#[derive(Debug, Default, Clone, Copy)]
pub struct PullOpts {
    /// `-a`：保留文件时间戳。
    pub preserve_times: bool,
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
    let serial = resolve_serial(client, serial)?;
    let caps = SyncCaps::from_features(&client.device_features(&serial));
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();

    let local_path = Path::new(local);
    let into_dir = local.ends_with('/') || remotes.len() > 1 || local_path.is_dir();

    let mut total = 0u64;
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
        pull_recursive(&mut stream, remote, &target, stat, opts, caps, &mut total)?;
    }

    let _ = sync_quit(&mut stream);
    eprintln!(
        "\npull {} path(s) -> {local} complete ({total} bytes)",
        remotes.len()
    );
    Ok(())
}

fn pull_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    remote: &str,
    local: &Path,
    stat: FileStat,
    opts: PullOpts,
    caps: SyncCaps,
    total: &mut u64,
) -> Result<()> {
    if stat.is_dir() {
        std::fs::create_dir_all(local)?;
        let entries = caps.list(stream, remote)?;
        for entry in entries.iter().filter(|e| e.name != "." && e.name != "..") {
            let child_remote = format!("{}/{}", remote.trim_end_matches('/'), entry.name);
            let child_local = local.join(&entry.name);
            // ls_v2 的 DENT2 自带 mode/size/mtime，直接复用省掉一次 STAT 往返；
            // v1 的 DENT 无 size/mtime，仍需单独 STAT。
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
                total,
            )?;
        }
    } else {
        if let Some(parent) = local.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        if caps.sendrecv_v2 && stat.size > 64 * 1024 {
            pull_file_v2(stream, remote, local, |n| *total += n)?;
        } else {
            pull_file(stream, remote, local, |n| *total += n)?;
        }
        if opts.preserve_times && stat.mtime > 0 {
            set_mtime(local, stat.mtime);
        }
    }
    Ok(())
}

/// 把本地文件的修改时间设为远端 mtime（`-a`）。失败只忽略：
/// 某些文件系统（FAT、部分网络盘）不支持设置时间。
fn set_mtime(path: &Path, secs: u64) {
    let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) else {
        return;
    };
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    let times = std::fs::FileTimes::new().set_modified(t);
    let _ = f.set_times(times);
}
