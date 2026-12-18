//! `adb install` / `install-multiple` -- push APKs and install via `pm install*`.
//!
//! Flags map one-to-one to official adb: `-r` replace, `-d` allow downgrade, `-g` grant all
//! permissions, `-t` allow test packages, `-s` install to sdcard, `--instant` for instant apps.
//! `-l` (forward lock) is deprecated upstream; accepted and ignored here.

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
    /// Common flag string for `pm install*` (without `-S`).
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
        // `-l` has had no effect since Android 6; kept only for CLI compatibility.
        let _ = self.forward_lock;
        f
    }
}

fn is_apex(path: &str) -> bool {
    path.to_ascii_lowercase().ends_with(".apex")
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

/// Push an APK to /data/local/tmp and return the remote path.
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
    check_apk(apk)?;
    if is_apex(apk) {
        return install_apex_stream(client, &serial, apk, opts);
    }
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

/// `adb install foo.apex`: AOSP only supports APEX through streamed install
/// (`cmd package install -S <size> --apex` with the package on stdin). The
/// device must advertise the `apex` feature.
fn install_apex_stream(
    client: &mut AdbClient,
    serial: &str,
    apk: &str,
    opts: InstallOpts,
) -> Result<()> {
    if !client.device_has_feature(serial, "apex") {
        crate::bail!(".apex is not supported on the target device");
    }
    let size = std::fs::metadata(apk)?.len();
    let cmd = format!("cmd package install {}-S {} --apex", opts.pm_flags(), size);
    let (out, err, code) = shell_exec::capture_file_stdin(client, serial, &cmd, Path::new(apk))?;
    let text = String::from_utf8_lossy(&out).into_owned();
    print!("{text}");
    if code != 0 || !text.contains("Success") {
        let err_text = String::from_utf8_lossy(&err);
        let reason = err_text
            .lines()
            .next()
            .or_else(|| text.lines().next())
            .unwrap_or("apex install did not report Success");
        crate::bail!("install failed: {}", reason.trim());
    }
    Ok(())
}

/// `adb install-multiple [-lrtsdpg] [--instant] <apk>...`
///
/// Session-based PackageManager install: `install-create` -> `install-write`
/// (once per split, data fed over stdin) -> `install-commit`.
pub fn run_multiple(
    client: &mut AdbClient,
    serial: Option<&str>,
    apks: &[String],
    opts: InstallOpts,
) -> Result<()> {
    if apks.is_empty() {
        crate::bail!("install-multiple requires at least one APK");
    }
    if apks.iter().any(|p| is_apex(p)) {
        crate::bail!("APEX packages are not compatible with install-multiple");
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
        // Stream the APK straight to the device: `fs::read` would hold the whole
        // file in memory, which for a multi-GB split is the difference between
        // 1 MiB and N GiB peak RSS.
        let size = std::fs::metadata(apk)?.len();
        let name = apk_name(apk);
        let cmd = format!("pm install-write -S {} {} {} -", size, session, name);
        let (out, err, code) =
            shell_exec::capture_file_stdin(client, &serial, &cmd, Path::new(apk))?;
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
