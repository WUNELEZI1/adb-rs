//! `adb install` / `install-multiple` —— 推送 APK 后用 `pm install*` 安装。
//!
//! 标志位与官方一一对应：`-r` 覆盖、`-d` 允许降级、`-g` 授予全部权限、
//! `-t` 允许 test 包、`-s` 装到 sdcard、`--instant` 即时应用。
//! `-l`（forward lock）在官方已废弃，这里接受但忽略。

use std::path::Path;

use crate::client::AdbClient;
use crate::command::{resolve_serial, shell_exec};
use crate::error::Result;
use crate::protocol::push::push_file;

#[derive(Debug, Default, Clone, Copy)]
pub struct InstallOpts {
    pub replace: bool,
    pub downgrade: bool,
    pub grant: bool,
    pub test_only: bool,
    pub sdcard: bool,
    pub forward_lock: bool,
    pub instant: bool,
}

impl InstallOpts {
    /// `pm install*` 的公共标志串（不含 `-S`）。
    fn pm_flags(&self) -> String {
        let mut f = String::new();
        if self.replace {
            f.push_str("-r ");
        }
        if self.downgrade {
            f.push_str("-d ");
        }
        if self.grant {
            f.push_str("-g ");
        }
        if self.test_only {
            f.push_str("-t ");
        }
        if self.sdcard {
            f.push_str("-s ");
        }
        if self.instant {
            f.push_str("--instant ");
        }
        // `-l` 自 Android 6 起无效果，仅为 CLI 兼容保留。
        let _ = self.forward_lock;
        f
    }
}

fn apk_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "app.apk".into())
}

fn check_apk(path: &str) -> Result<()> {
    let lower = path.to_ascii_lowercase();
    if !(lower.ends_with(".apk") || lower.ends_with(".apex")) {
        crate::bail!("filename doesn't end .apk or .apex: {path}");
    }
    Ok(())
}

/// 把 APK 推到 /data/local/tmp，返回远端路径。
fn push_apk(client: &mut AdbClient, serial: &str, apk: &str) -> Result<String> {
    check_apk(apk)?;
    let remote = format!("/data/local/tmp/{}", apk_name(apk));
    client.transport(serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();
    push_file(&mut stream, Path::new(apk), &remote, |_| {})?;
    Ok(remote)
}

/// `adb install [-lrtsdg] [--instant] <apk>`
pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    apk: &str,
    opts: InstallOpts,
) -> Result<()> {
    let serial = resolve_serial(client, serial)?;
    let remote = push_apk(client, &serial, apk)?;
    let cmd = format!("pm install {}{remote}", opts.pm_flags());
    let (out, err, code) = shell_exec::capture(client, &serial, &cmd, None)?;
    let text = String::from_utf8_lossy(&out).into_owned();
    print!("{text}");
    if code != 0 || !text.contains("Success") {
        let err_text = String::from_utf8_lossy(&err);
        let reason = text
            .lines()
            .find(|l| l.contains("Failure") || l.contains("Exception"))
            .or_else(|| err_text.lines().next())
            .unwrap_or("pm install did not report Success");
        crate::bail!("install failed: {}", reason.trim());
    }
    Ok(())
}

/// `adb install-multiple [-lrtsdpg] [--instant] <apk>...`
///
/// 使用 PackageManager 的会话式安装：`install-create` → `install-write`
/// （每个分包一次，stdin 喂数据）→ `install-commit`。
pub fn run_multiple(
    client: &mut AdbClient,
    serial: Option<&str>,
    apks: &[String],
    opts: InstallOpts,
) -> Result<()> {
    if apks.is_empty() {
        crate::bail!("install-multiple requires at least one APK");
    }
    let serial = resolve_serial(client, serial)?;

    let mut remotes = Vec::new();
    for apk in apks {
        remotes.push(push_apk(client, &serial, apk)?);
    }

    let create = format!("pm install-create {}", opts.pm_flags());
    let out = shell_exec::capture_ok(client, &serial, &create)?;
    print!("{out}");
    let session = out
        .split('[')
        .nth(1)
        .and_then(|s| s.split(']').next())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .ok_or_else(|| crate::anyhow!("could not parse install session id from: {out}"))?;

    for (apk, remote) in apks.iter().zip(&remotes) {
        let data = std::fs::read(apk)?;
        let name = apk_name(apk);
        let cmd = format!("pm install-write -S {} {} {} -", data.len(), session, name);
        let (out, err, code) = shell_exec::capture(client, &serial, &cmd, Some(&data))?;
        if code != 0 || !String::from_utf8_lossy(&out).contains("Success") {
            let detail = String::from_utf8_lossy(&err).trim().to_string();
            crate::bail!(
                "install-write failed for {remote}: {}",
                if detail.is_empty() {
                    String::from_utf8_lossy(&out).trim().to_string()
                } else {
                    detail
                }
            );
        }
    }

    let out = shell_exec::capture_ok(client, &serial, &format!("pm install-commit {session}"))?;
    print!("{out}");
    if !out.contains("Success") {
        crate::bail!("install-commit failed: {}", out.trim());
    }
    Ok(())
}
