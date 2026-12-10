//! `adb push [--sync] <local>... <remote>`
//!
//! Recursive directory push; with `--sync`, STAT the remote first and skip entries whose size
//! and mtime both match (the same rule as official `adb push --sync`).

use std::path::Path;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::{Context, Result};
use crate::protocol::push::{push_file, push_file_v2, push_file_v2_lz4};
use crate::protocol::sync::{
    DirEntry, FileStat, sync_list, sync_list_v2, sync_quit, sync_stat, sync_stat_v2,
};

/// Sync extensions supported by the device (from the CNXN banner).
#[derive(Clone, Copy, Default)]
pub struct SyncCaps {
    pub stat_v2: bool,
    pub sendrecv_v2: bool,
    pub sendrecv_v2_lz4: bool,
    pub ls_v2: bool,
}

impl SyncCaps {
    pub fn from_features(features: &[String]) -> Self {
        Self {
            stat_v2: features.iter().any(|f| f == "stat_v2"),
            sendrecv_v2: features.iter().any(|f| f == "sendrecv_v2"),
            sendrecv_v2_lz4: features.iter().any(|f| f == "sendrecv_v2_lz4"),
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

    /// List a directory per device capability: use `LIS2` when `ls_v2` is supported, else v1 `LIST`.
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
    /// Push only changed files (size + mtime rule).
    pub sync: bool,
    /// Negotiate LZ4 compression on `sendrecv_v2` when the device advertises it.
    pub compress: bool,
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
            // Directory: contents go into remote (single source) or remote/<dirname> (multiple sources).
            let dest = if locals.len() > 1 {
                format!("{}/{}", remote.trim_end_matches('/'), name)
            } else {
                remote.trim_end_matches('/').to_string()
            };
            push_recursive(
                &mut stream,
                path,
                &dest,
                opts,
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
                opts,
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

/// Push a single file; skipped when `--sync` considers it unchanged.
fn push_one<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    opts: PushOpts,
    caps: SyncCaps,
    total: &mut u64,
    skipped: &mut u64,
) -> Result<()> {
    let local_meta = std::fs::metadata(local)?;
    if opts.sync {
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
    // Large files use sendrecv_v2 (1 MiB chunks); small files stay on v1, matching official behaviour
    // and avoiding an extra setup round-trip per small file.
    if caps.sendrecv_v2 && local_meta.len() > 64 * 1024 {
        if opts.compress && caps.sendrecv_v2_lz4 {
            push_file_v2_lz4(stream, local, remote, |n| *total += n)
        } else {
            push_file_v2(stream, local, remote, |n| *total += n)
        }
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
    opts: PushOpts,
    caps: SyncCaps,
    total: &mut u64,
    skipped: &mut u64,
) -> Result<()> {
    // Do not send SEND for directories: official adb sends full file paths only, letting adbd's
    // fixed_push_mkdir create parents. Sending `SEND dir/,16877` to an API 30
    // adbd opens it as a regular file and answers FAIL "couldn't create file: Is a directory".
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
                opts,
                caps,
                total,
                skipped,
            )?;
        } else {
            push_one(
                stream,
                &child_local,
                &child_remote,
                opts,
                caps,
                total,
                skipped,
            )?;
        }
    }
    Ok(())
}

/// Remote stat wrapper reused by pull (keeps error messages consistent).
pub fn remote_stat<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    remote: &str,
) -> Result<FileStat> {
    sync_stat(stream, remote)
}
