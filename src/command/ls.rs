//! `adb-rs ls [-l] [-R] <remote>` — list a device directory via the `sync:`
//! LIST protocol.

use crate::error::Result;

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

pub fn run(client: &mut AdbClient, serial: Option<&str>, remote: &str, opts: LsOpts) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();
    list_recursive(&mut stream, remote, &opts, 0)?;
    let _ = sync_quit(&mut stream);
    Ok(())
}

fn list_recursive<S: std::io::Read + std::io::Write + Unpin>(
    stream: &mut S,
    path: &str,
    opts: &LsOpts,
    depth: usize,
) -> Result<()> {
    let entries = sync_list(stream, path)?;
    for entry in &entries {
        let child = format!("{}/{}", path.trim_end_matches('/'), entry.name);
        if opts.long {
            println!(
                "{:o}\t{:>12}\t{:>12}\t{}",
                entry.mode, entry.size, entry.mtime, entry.name
            );
        } else {
            let _ = depth;
            println!("{}", entry.name);
        }
        if opts.recursive && entry.is_dir() {
            println!("{}:", child);
            list_recursive(stream, &child, opts, depth + 1)?;
        }
    }
    Ok(())
}
