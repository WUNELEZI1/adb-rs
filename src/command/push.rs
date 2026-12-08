//! `adb push [--sync] <local>... <remote>`
//!
//! 目录递归推送；`--sync` 时先对远端做 STAT，大小与 mtime 都一致的跳过
//! （与官方 `adb push --sync` 的判据一致）。

use std::path::Path;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::{Context, Result};
use crate::protocol::push::{push_file, push_file_v2};
use crate::protocol::sync::{
    DirEntry, FileStat, sync_list, sync_list_v2, sync_quit, sync_stat, sync_stat_v2,
};

/// 设备支持的 sync 扩展（来自 CNXN banner）。
#[derive(Clone, Copy, Default)]
pub struct SyncCaps {
    pub stat_v2: bool,
    pub sendrecv_v2: bool,
    pub ls_v2: bool,
}

impl SyncCaps {
    pub fn from_features(features: &[String]) -> Self {
        Self {
            stat_v2: features.iter().any(|f| f == "stat_v2"),
            sendrecv_v2: features.iter().any(|f| f == "sendrecv_v2"),
            ls_v2: features.iter().any(|f| f == "ls_v2"),
        }
    }

    pub fn stat<S: std::io::Read + std::io::Write + Unpin>(
        &self,
        stream: &mut S,
        path: &str,
    ) -> Result<FileStat> {
        if self.stat_v2 {
            sync_stat_v2(stream, path)
        } else {
            sync_stat(stream, path)
        }
    }

    /// 按设备能力列举目录：支持 `ls_v2` 走 `LS2`，否则回退 v1 `LIST`。
    pub fn list<S: std::io::Read + std::io::Write + Unpin>(
        &self,
        stream: &mut S,
        path: &str,
    ) -> Result<Vec<DirEntry>> {
        if self.ls_v2 {
            sync_list_v2(stream, path)
        } else {
            sync_list(stream, path)
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PushOpts {
    /// 只推有变化的文件（size + mtime 判据）。
    pub sync: bool,
}

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    locals: &[String],
    remote: &str,
    opts: PushOpts,
) -> Result<()> {
    if locals.is_empty() {
        crate::bail!("push requires at least one local path");
    }
    let serial = resolve_serial(client, serial)?;
    let caps = SyncCaps::from_features(&client.device_features(&serial));
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();

    let dest_is_dir = remote.ends_with('/') || locals.len() > 1;
    let mut total = 0u64;
    let mut skipped = 0u64;

    for local in locals {
        let path = Path::new(local);
        let meta = std::fs::metadata(path).with_context(|| format!("stat local path {local}"))?;
        let name = path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| local.clone());

        if meta.is_dir() {
            // 目录：内容倒进 remote（单源）或 remote/<目录名>（多源）。
            let dest = if locals.len() > 1 {
                format!("{}/{}", remote.trim_end_matches('/'), name)
            } else {
                remote.trim_end_matches('/').to_string()
            };
            push_recursive(
                &mut stream,
                path,
                &dest,
                opts.sync,
                caps,
                &mut total,
                &mut skipped,
            )?;
        } else {
            let dest = if dest_is_dir {
                format!("{}/{}", remote.trim_end_matches('/'), name)
            } else {
                remote.to_string()
            };
            push_one(
                &mut stream,
                path,
                &dest,
                opts.sync,
                caps,
                &mut total,
                &mut skipped,
            )?;
        }
    }

    let _ = sync_quit(&mut stream);
    let skipped_note = if skipped > 0 {
        format!(", {skipped} skipped")
    } else {
        String::new()
    };
    eprintln!(
        "\npush {} file(s) -> {remote} complete ({total} bytes{skipped_note})",
        locals.len()
    );
    Ok(())
}

/// 单文件推送；`--sync` 命中时跳过。
fn push_one<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    sync: bool,
    caps: SyncCaps,
    total: &mut u64,
    skipped: &mut u64,
) -> Result<()> {
    let local_meta = std::fs::metadata(local)?;
    if sync {
        let local_mtime = mtime_of(&local_meta);
        if let Ok(stat) = caps.stat(stream, remote)
            && stat.is_file()
            && stat.size == local_meta.len()
            && stat.mtime == local_mtime
        {
            *skipped += 1;
            return Ok(());
        }
    }
    // 大文件走 sendrecv_v2（1 MiB 块），小文件仍用 v1：与官方实测行为一致，
    // 也避免为每个小文件多花一次 setup 往返。
    if caps.sendrecv_v2 && local_meta.len() > 64 * 1024 {
        push_file_v2(stream, local, remote, |n| *total += n)
    } else {
        push_file(stream, local, remote, |n| *total += n)
    }
}

fn mtime_of(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn push_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    sync: bool,
    caps: SyncCaps,
    total: &mut u64,
    skipped: &mut u64,
) -> Result<()> {
    // 不单独为目录发 SEND：官方 adb 只按文件发送完整路径，由 adbd 的
    // fixed_push_mkdir 自动创建父目录。发 `SEND dir/,16877` 在 API 30 的
    // adbd 上会被当成普通文件 open()，回 FAIL "couldn't create file: Is a directory"。
    let entries = std::fs::read_dir(local)?;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let child_local = local.join(&name);
        let child_name = name.to_string_lossy();
        let child_remote = format!("{}/{}", remote.trim_end_matches('/'), child_name);
        let meta = std::fs::metadata(&child_local)?;
        if meta.is_dir() {
            push_recursive(
                stream,
                &child_local,
                &child_remote,
                sync,
                caps,
                total,
                skipped,
            )?;
        } else {
            push_one(
                stream,
                &child_local,
                &child_remote,
                sync,
                caps,
                total,
                skipped,
            )?;
        }
    }
    Ok(())
}

/// 供 pull 复用的远端 stat 包装（保持错误信息一致）。
pub fn remote_stat<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    remote: &str,
) -> Result<FileStat> {
    sync_stat(stream, remote)
}
