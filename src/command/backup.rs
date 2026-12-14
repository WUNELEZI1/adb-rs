//! `adb backup` / `adb restore` — wire-compatible with official adb's deprecated
//! backup service.
//!
//! Verified against official adb 1.0.41 wire captures (see docs):
//!   * `backup: '-all' '-apk'\0`   -- single-quoted args separated by spaces
//!   * `restore:\0`                -- no args; archive bytes follow
//!
//! The `-f FILE` option is client-side and is not sent to the device. The device needs GUI
//! confirmation and would wait forever in automation, so reads time out; the `.ab` body is
//! produced by the device-side backupmanager and passed through verbatim.

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::command::drain_stream;
use crate::command::resolve_serial;
use crate::error::{Context, Result};

const BACKUP_FLAGS: &[&str] = &[
    "-apk",
    "-noapk",
    "-obb",
    "-noobb",
    "-shared",
    "-noshared",
    "-all",
    "-system",
    "-nosystem",
];

/// Parse raw `backup` arguments into (local output file, service parameter list).
/// Matches official behaviour: error when neither `-all/-shared` nor a package is given.
fn parse_backup_args(args: &[String]) -> Result<(String, Vec<String>)> {
    let mut file = String::new();
    let mut params: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-f" {
            if i + 1 >= args.len() {
                crate::bail!("backup: -f requires a filename");
            }
            file = args[i + 1].clone();
            i += 2;
            continue;
        }
        if let Some(f) = a.strip_prefix("-f=") {
            file = f.to_string();
            i += 1;
            continue;
        }
        if BACKUP_FLAGS.contains(&a.as_str()) {
            // Official adb sends flags verbatim (including the leading `-`), wrapped in single quotes.
            params.push(a.clone());
        } else if a.starts_with('-') {
            crate::bail!("backup: unknown option {a}");
        } else {
            // package name
            params.push(a.clone());
        }
        i += 1;
    }
    let has_scope = params.iter().any(|p| p == "-all" || p == "-shared");
    let has_package = params.iter().any(|p| !p.starts_with('-'));
    if !has_scope && !has_package {
        crate::bail!("backup either needs a list of packages or -all/-shared");
    }
    if file.is_empty() {
        // Official `adb backup` writes to backup.ab in the CWD when -f is omitted.
        file = "backup.ab".to_string();
    }
    Ok((file, params))
}

/// Render parameters in official wire format: `'-all' '-apk'`, escaping with backslashes.
fn quote_backup_params(params: &[String]) -> String {
    params
        .iter()
        .map(|p| {
            let escaped = p.replace('\\', "\\\\").replace('\'', "\\'");
            format!("'{escaped}'")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn backup(client: &mut AdbClient, serial: Option<&str>, args: &[String]) -> Result<()> {
    eprintln!("WARNING: adb backup is deprecated and may be removed in a future release");
    let (file, params) = parse_backup_args(args)?;
    let s = resolve_serial(client, serial)?;
    client.transport(&s)?;
    let service = format!("backup: {}", quote_backup_params(&params));
    client.open_device_service(&service)?;
    let mut stream = client.take_stream();

    // The device asks the user to confirm on screen. If declined/unsupported, adbd returns FAIL and closes;
    // once confirmed it streams the .ab bytes. A single timed peek distinguishes the two cases.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(
        crate::client::default_read_timeout_ms(),
    )));
    let mut peek = [0u8; 64];
    match stream.read(&mut peek) {
        Ok(0) => {
            crate::bail!("backup failed: device closed the connection (backup not confirmed?)")
        }
        Ok(n) => {
            let text = String::from_utf8_lossy(&peek[..n]);
            if text.starts_with("FAIL") {
                crate::bail!("backup failed: {}", text.trim_start_matches("FAIL").trim());
            }
            // Confirmed: the peeked bytes are the start of the .ab data; write the rest of the file.
            let mut f = std::fs::File::create(&file).with_context(|| format!("create {file}"))?;
            f.write_all(&peek[..n])?;
            let mut total = n as u64;
            let mut buf = [0u8; 65536];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(k) => {
                        f.write_all(&buf[..k])?;
                        total += k as u64;
                    }
                }
            }
            eprintln!(
                "{}",
                crate::log::green(&format!("✓ backup complete ({total} bytes) -> {file}"))
            );
            Ok(())
        }
        Err(_) => {
            // Timeout: the device is waiting for GUI confirmation; report it as official does.
            crate::bail!("backup failed: timed out waiting for device confirmation")
        }
    }
}

pub fn restore(client: &mut AdbClient, serial: Option<&str>, args: &[String]) -> Result<()> {
    eprintln!("WARNING: adb restore is deprecated and may be removed in a future release");
    if args.is_empty() {
        crate::bail!("usage: adb restore FILENAME [ARG]...");
    }
    let file = &args[0];
    let mut f = std::fs::File::open(file).with_context(|| format!("open {file}"))?;
    let s = resolve_serial(client, serial)?;
    client.transport(&s)?;
    client.open_device_service("restore:")?;
    let mut stream = client.take_stream();

    // Same as backup: the device needs GUI confirmation. Peek once so FAIL text is not written into the archive.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(
        crate::client::default_read_timeout_ms(),
    )));
    let mut peek = [0u8; 64];
    match stream.read(&mut peek) {
        Ok(0) => crate::bail!("restore failed: device closed the connection"),
        Ok(n) => {
            let text = String::from_utf8_lossy(&peek[..n]);
            if text.starts_with("FAIL") {
                crate::bail!("restore failed: {}", text.trim_start_matches("FAIL").trim());
            }
            // The device is ready (OKAY or direct receive); write the archive bytes.
            let mut buf = [0u8; 65536];
            let mut total = 0u64;
            loop {
                let k = f.read(&mut buf)?;
                if k == 0 {
                    break;
                }
                stream.write_all(&buf[..k]).context("restore write")?;
                total += k as u64;
            }
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let out = drain_stream(stream);
            let out = String::from_utf8_lossy(&out);
            if !out.trim().is_empty() {
                print!("{out}");
            }
            eprintln!(
                "{}",
                crate::log::green(&format!("✓ restore complete ({total} bytes)"))
            );
            Ok(())
        }
        Err(_) => crate::bail!("restore failed: timed out waiting for device confirmation"),
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    fn s(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn backup_args_all_apk_with_file() {
        let (file, params) = parse_backup_args(&s(&["-all", "-apk", "-f", "/tmp/x.ab"])).unwrap();
        assert_eq!(file, "/tmp/x.ab");
        assert_eq!(params, s(&["-all", "-apk"]));
        // Matches the official wire capture: `backup: '-all' '-apk'`
        assert_eq!(quote_backup_params(&params), "'-all' '-apk'");
    }

    #[test]
    fn backup_args_packages_and_flags_interleaved() {
        let (file, params) = parse_backup_args(&s(&[
            "com.example.app",
            "-nosystem",
            "-f=out.ab",
            "com.other",
        ]))
        .unwrap();
        assert_eq!(file, "out.ab");
        assert_eq!(params, s(&["com.example.app", "-nosystem", "com.other"]));
        assert_eq!(
            quote_backup_params(&params),
            "'com.example.app' '-nosystem' 'com.other'"
        );
    }

    #[test]
    fn backup_requires_scope_or_package() {
        assert!(parse_backup_args(&s(&["-f", "x.ab"])).is_err());
        assert!(parse_backup_args(&s(&["-apk"])).is_err());
        assert!(parse_backup_args(&s(&["-all"])).is_ok());
        assert!(parse_backup_args(&s(&["com.example.app"])).is_ok());
    }

    #[test]
    fn backup_default_file() {
        let (file, _) = parse_backup_args(&s(&["-all"])).unwrap();
        assert_eq!(file, "backup.ab");
    }

    #[test]
    fn quote_escapes_single_quote_and_backslash() {
        let q = quote_backup_params(&s(&["a'b", "c\\d"]));
        assert_eq!(q, "'a\\'b' 'c\\\\d'");
    }

    #[test]
    fn unknown_option_rejected() {
        assert!(parse_backup_args(&s(&["-bogus", "-all"])).is_err());
    }
}
