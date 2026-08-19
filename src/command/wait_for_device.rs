//! `adb-rs wait-for-device` / `wait-for-usb` / `wait-for-local`.
//!
//! Polls `host:devices-l` (client-side, exactly like AOSP `adb wait-for-*`)
//! until a matching online device appears. `wait-for-usb` / `wait-for-local`
//! restrict the match by the transport-kind column that `host:devices-l`
//! reports, so the classification is exact rather than guessed from the serial
//! format. Falls back to `host:devices` + serial heuristics only if the long
//! service is unavailable (e.g. a foreign daemon).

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
        let hit = match client.host_command("host:devices-l").await {
            Ok(data) => {
                let text = String::from_utf8_lossy(&data);
                match_kind_long(&text, kind)
            }
            // Fall back to the plain listing (serial-format heuristic).
            Err(_) => {
                let data = client.host_command("host:devices").await?;
                let text = String::from_utf8_lossy(&data);
                match_kind_fallback(&text, kind)
            }
        };
        if hit {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Match against the `host:devices-l` format: `serial\tstate\tkind` rows.
fn match_kind_long(text: &str, kind: WaitKind) -> bool {
    let online: Vec<(&str, &str)> = text
        .lines()
        .filter_map(|l| {
            let mut parts = l.split('\t');
            let serial = parts.next()?;
            let state = parts.next()?;
            let k = parts.next().unwrap_or("");
            (state == "device").then(|| (serial, k))
        })
        .collect();
    match kind {
        WaitKind::Any => !online.is_empty(),
        WaitKind::Usb => online.iter().any(|(_, k)| *k == "usb"),
        WaitKind::Local => online.iter().any(|(_, k)| *k == "tcp"),
    }
}

/// Fallback for a daemon that doesn't speak `host:devices-l`: infer the
/// transport from the serial format (TCP serials carry a `host:port` suffix).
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
