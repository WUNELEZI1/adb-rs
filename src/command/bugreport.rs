//! `adb bugreport [FILE]` — generate on-device via `bugreportz -p`, then pull it.

use std::path::Path;

use crate::client::AdbClient;
use crate::command::{resolve_serial, shell_exec};
use crate::error::{Context, Result};

pub fn run(client: &mut AdbClient, serial: Option<&str>, path: Option<&str>) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    // `bugreportz -p` only creates a file and returns "OK:/path", which is simpler and more
    // reliable than consuming the streaming zip from the `bugreport:` service.
    let out = shell_exec::capture_ok(client, &s, "bugreportz -p")?;
    let remote = out
        .lines()
        .find_map(|l| l.trim().strip_prefix("OK:"))
        .context("bugreportz did not return a path (is the device rooted/permissive?)")?
        .to_string();
    let local = path.map(|p| p.to_string()).unwrap_or_else(|| {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("bugreport-{stamp}.zip")
    });

    client.transport(&s)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();
    crate::protocol::pull::pull_file(&mut stream, &remote, Path::new(&local), |_| {})?;
    // Delete the on-device copy after generation (official adb cleans up too).
    let _ = shell_exec::capture(client, &s, &format!("rm -f {remote}"), None);
    println!("bugreport written to {local}");
    Ok(())
}
