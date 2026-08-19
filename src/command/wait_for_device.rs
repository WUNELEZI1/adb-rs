//! `adb-rs wait-for-device` / `wait-for-usb` / `wait-for-local`.
//!
//! Polls `host:devices` (client-side, exactly like AOSP `adb wait-for-*`) until
//! a matching online device appears. `wait-for-usb` / `wait-for-local` restrict
//! the match by transport kind, inferred from the serial format: TCP transports
//! carry a `host:port` suffix, USB serials do not.

use anyhow::Result;
use std::time::Duration;

use crate::client::AdbClient;

/// Which device transport to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitKind {
    Any,
    Usb,
    Local,
}

pub async fn run(
    client: &mut AdbClient,
    kind: WaitKind,
    timeout: Option<Duration>,
) -> Result<()> {
    let deadline = timeout.map(|t| tokio::time::Instant::now() + t);
    loop {
        if let Some(d) = deadline {
            if tokio::time::Instant::now() >= d {
                anyhow::bail!("timeout waiting for device");
            }
        }
        let data = client.host_command("host:devices").await?;
        let text = String::from_utf8_lossy(&data);
        let online: Vec<&str> = text
            .lines()
            .filter(|l| l.ends_with("device"))
            .filter_map(|l| l.split('\t').next())
            .collect();
        let hit = match kind {
            WaitKind::Any => !online.is_empty(),
            WaitKind::Usb => online.iter().any(|s| !s.contains(':')),
            WaitKind::Local => online.iter().any(|s| s.contains(':')),
        };
        if hit {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
