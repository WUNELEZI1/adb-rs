//! `adb uninstall [-k] <package>` — remove a package through `pm uninstall`.

use crate::client::AdbClient;
use crate::command::{resolve_serial, shell_exec};
use crate::error::Result;

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    keep_data: bool,
    package: &str,
) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let cmd = format!(
        "pm uninstall {}{package}",
        if keep_data { "-k " } else { "" }
    );
    let (out, err, code) = shell_exec::capture(client, &s, &cmd, None)?;
    let text = String::from_utf8_lossy(&out).into_owned();
    print!("{text}");
    if code != 0 || !text.contains("Success") {
        let err_text = String::from_utf8_lossy(&err).into_owned();
        let detail = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .or_else(|| err_text.lines().next())
            .unwrap_or("pm uninstall did not report Success");
        crate::bail!("uninstall failed: {}", detail.trim());
    }
    Ok(())
}
