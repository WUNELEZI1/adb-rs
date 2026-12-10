//! `adb-rs wait-for-device` / `wait-for-usb` / `wait-for-local`.
//!
//! Polls `host:devices` (client-side, exactly like AOSP `adb wait-for-*`)
//! until a matching online device appears. `wait-for-usb` / `wait-for-local`
//! classify by serial format: ADB TCP serials are always `host:port`, USB
//! serials never contain ':' — the same heuristic AOSP's client uses.

use crate::error::Result;
use std::time::Duration;

use crate::client::AdbClient;

/// Which device transport to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitKind {
    Any,
    Usb,
    Local,
}

pub fn run(client: &mut AdbClient, kind: WaitKind, timeout: Option<Duration>) -> Result<()> {
    let deadline = timeout.map(|t| std::time::Instant::now() + t);
    loop {
        if let Some(d) = deadline
            && std::time::Instant::now() >= d
        {
            crate::bail!("timeout waiting for device");
        }
        let data = client.host_command("host:devices")?;
        let text = String::from_utf8_lossy(&data);
        let hit = match_kind_fallback(&text, kind);
        if hit {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Infer the transport from the serial format (TCP is `host:port`; USB serials contain no ':').
fn match_kind_fallback(text: &str, kind: WaitKind) -> bool {
    let online: Vec<&str> = text
        .lines()
        .filter(|l| l.ends_with("device"))
        .filter_map(|l| l.split('\t').next())
        .collect();
    match kind {
        WaitKind::Any => !online.is_empty(),
        WaitKind::Usb => online.iter().any(|s| !s.contains(':')),
        WaitKind::Local => online.iter().any(|s| s.contains(':')),
    }
}
