//! `adb push <local> <remote>` (recursive: directories are pushed whole).

use std::path::Path;

use crate::error::{Context, Result};

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::push::push_file;
use crate::protocol::sync::sync_quit;

pub fn run(client: &mut AdbClient, serial: Option<&str>, local: &str, remote: &str) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();

    let local_path = Path::new(local);
    let meta = std::fs::metadata(local_path).with_context(|| format!("stat local path {local}"))?;

    let mut total = 0u64;
    if meta.is_dir() {
        // Dest is a directory: push the whole tree under `remote`.
        let dest = remote.trim_end_matches('/').to_string();
        push_recursive(&mut stream, local_path, &dest, &mut total)?;
    } else {
        // Single file: if `remote` ends with '/', append the file name.
        let file_name = local_path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| local.to_string());
        let dest = if remote.ends_with('/') {
            format!("{remote}{file_name}")
        } else {
            remote.to_string()
        };
        push_file(&mut stream, local_path, &dest, |n| total += n)?;
    }

    let _ = sync_quit(&mut stream);
    eprintln!("\npush {local} -> {remote} complete ({total} bytes)");
    Ok(())
}

fn push_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    local: &Path,
    remote: &str,
    total: &mut u64,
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
            push_recursive(stream, &child_local, &child_remote, total)?;
        } else {
            push_file(stream, &child_local, &child_remote, |n| *total += n)?;
        }
    }
    Ok(())
}
