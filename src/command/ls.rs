//! `adb-rs ls [-l] [-R] <remote>` — list a device directory via the `sync:`
//! LIST protocol (LIST v1 or LS2 v2 depending on device features).

use crate::error::Result;

use crate::client::AdbClient;
use crate::command::push::SyncCaps;
use crate::command::resolve_serial;
use crate::protocol::sync::sync_quit;

#[derive(Default)]
pub struct LsOpts {
    /// Long format: show mode, size, and mtime.
    pub long: bool,
    /// Recurse into subdirectories.
    pub recursive: bool,
}

pub fn run(client: &mut AdbClient, serial: Option<&str>, remote: &str, opts: LsOpts) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    let caps = SyncCaps::from_features(&client.device_features(&serial));
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();
    list_recursive(&mut stream, remote, &opts, caps)?;
    let _ = sync_quit(&mut stream);
    Ok(())
}

fn list_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    path: &str,
    opts: &LsOpts,
    caps: SyncCaps,
) -> Result<()> {
    let entries = caps.list(stream, path)?;
    for entry in &entries {
        let child = format!("{}/{}", path.trim_end_matches('/'), entry.name);
        if opts.long {
            println!(
                "{:o}\t{:>12}\t{:>12}\t{}",
                entry.mode, entry.size, entry.mtime, entry.name
            );
        } else {
            // Official `adb ls` default format: mode/size/mtime as 8 hex digits plus the name.
            println!(
                "{:08x} {:08x} {:08x} {}",
                entry.mode, entry.size as u32, entry.mtime as u32, entry.name
            );
        }
        // "." and ".." are listed too and must be skipped when recursing to avoid loops.
        if opts.recursive && entry.is_dir() && entry.name != "." && entry.name != ".." {
            println!("{}:", child);
            list_recursive(stream, &child, opts, caps)?;
        }
    }
    Ok(())
}
