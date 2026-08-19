//! `shell:` service helpers.

/// Build the `shell:<command>` service string.
///
/// Optional PTY parameters are appended as `;KEY=value` tokens, matching the
/// AOSP `adb shell` encoding (`shell:<cmd>;TERM=...;cols=...;rows=...`). When a
/// PTY is requested (`term.is_some()`) but a size is missing, the device falls
/// back to its defaults.
pub fn shell_service(
    command: &str,
    term: Option<&str>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> String {
    let mut s = format!("shell:{command}");
    if let Some(t) = term {
        s.push_str(&format!(";TERM={t}"));
    }
    if let Some(c) = cols {
        s.push_str(&format!(";cols={c}"));
    }
    if let Some(r) = rows {
        s.push_str(&format!(";rows={r}"));
    }
    s
}
