//! Remaining subcommands aligned with official adb: get-state / get-serialno / get-devpath /
//! start-server / usb / reconnect / attach / detach / remount / verity /
//! uninstall / bugreport / sideload / keygen。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;

use crate::auth::AuthKey;
use crate::client::AdbClient;
use crate::command::{resolve_serial, shell_exec};
use crate::error::{Context, Result};

/// Drain a service stream that has already been taken over.
fn drain(mut stream: TcpStream) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    out
}

/// Open a device service whose output we only read (remount / verity).
fn service_output(client: &mut AdbClient, serial: &str, service: &str) -> Result<String> {
    client.transport(serial)?;
    client.open_device_service(service)?;
    Ok(String::from_utf8_lossy(&drain(client.take_stream())).into_owned())
}

pub fn get_state(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let data = client.host_command(&format!("host:get-state:{s}"))?;
    println!("{}", String::from_utf8_lossy(&data).trim());
    Ok(())
}

pub fn get_serialno(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    if let Some(s) = serial {
        println!("{s}");
        return Ok(());
    }
    let data = client.host_command("host:devices")?;
    let text = String::from_utf8_lossy(&data);
    let first = text
        .lines()
        .filter(|l| l.ends_with("device"))
        .filter_map(|l| l.split('\t').next())
        .next();
    println!("{}", first.unwrap_or("unknown"));
    Ok(())
}

pub fn get_devpath(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let data = client.host_command(&format!("host:get-devpath:{s}"))?;
    println!("{}", String::from_utf8_lossy(&data).trim());
    Ok(())
}

pub fn start_server(_client: &mut AdbClient) -> Result<()> {
    // Constructing an AdbClient means the server is running (started automatically if needed).
    Ok(())
}

pub fn usb(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:usb")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn reconnect(client: &mut AdbClient, target: Option<&str>) -> Result<()> {
    let svc = match target.unwrap_or("") {
        "" => "host:reconnect".to_string(),
        t => format!("host:reconnect:{t}"),
    };
    let data = client.host_command(&svc)?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn attach(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:attach")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn detach(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:detach")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn remount(client: &mut AdbClient, serial: Option<&str>, force: bool) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let service = if force { "remount:-R" } else { "remount:" };
    let text = service_output(client, &s, service)?;
    print!("{text}");
    if text.to_ascii_lowercase().contains("remount failed") {
        crate::bail!("remount failed");
    }
    Ok(())
}

pub fn verity(client: &mut AdbClient, serial: Option<&str>, disable: bool) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let service = if disable {
        "disable-verity:"
    } else {
        "enable-verity:"
    };
    let text = service_output(client, &s, service)?;
    print!("{text}");
    let lower = text.to_ascii_lowercase();
    if lower.contains("error") || lower.contains("failed") {
        crate::bail!("`{service}` reported an error");
    }
    Ok(())
}

pub fn uninstall(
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

pub fn bugreport(client: &mut AdbClient, serial: Option<&str>, path: Option<&str>) -> Result<()> {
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

pub fn sideload(client: &mut AdbClient, serial: Option<&str>, file: &str) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let mut f = std::fs::File::open(file).with_context(|| format!("open {file}"))?;
    client.transport(&s)?;
    client.open_device_service("sideload:")?;
    let mut stream = client.take_stream();

    // When the device is not in sideload mode, adbd closes or answers FAIL immediately. Peek
    // once with a timeout: EOF/FAIL is an error, while a timeout means the device is receiving data.
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(300)));
    let mut head = [0u8; 4];
    match stream.read(&mut head) {
        Ok(0) => {
            crate::bail!("sideload connection failed: closed (device is not in sideload mode)")
        }
        Ok(n) => {
            let mut msg = head[..n].to_vec();
            let mut rest = [0u8; 256];
            if let Ok(k) = stream.read(&mut rest) {
                msg.extend_from_slice(&rest[..k]);
            }
            crate::bail!(
                "sideload connection failed: {}",
                String::from_utf8_lossy(&msg).trim()
            )
        }
        Err(_) => {}
    }
    let _ = stream.set_read_timeout(None);

    let mut buf = vec![0u8; 65536];
    let mut total = 0u64;
    let mut last_report = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n]).context("sideload write")?;
        total += n as u64;
        if total - last_report >= 4 * 1024 * 1024 {
            eprint!("\rsideload {total} bytes");
            last_report = total;
        }
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let out = drain(stream);
    eprintln!(
        "\n{}",
        crate::log::green(&format!("✓ sideload complete ({total} bytes)"))
    );
    let text = String::from_utf8_lossy(&out);
    if !text.trim().is_empty() {
        print!("{text}");
    }
    Ok(())
}

/// `adb sync [-l] [partition...]`: push `$ANDROID_PRODUCT_OUT/<partition>`
/// to `/<partition>` on the device (`sync` means push --sync).
pub fn sync(
    client: &mut AdbClient,
    serial: Option<&str>,
    list: bool,
    partitions: &[String],
) -> Result<()> {
    let root = std::env::var("ANDROID_PRODUCT_OUT")
        .context("ANDROID_PRODUCT_OUT is not set (adb sync needs a built product tree)")?;
    let s = resolve_serial(client, serial)?;
    let parts: Vec<String> = if partitions.is_empty() {
        ["system", "vendor", "product", "system_ext", "data"]
            .iter()
            .map(|p| p.to_string())
            .collect()
    } else {
        partitions.to_vec()
    };

    for part in parts {
        let local = Path::new(&root).join(&part);
        if !local.is_dir() {
            continue;
        }
        let remote = if part == "data" {
            "/data".to_string()
        } else {
            format!("/{part}")
        };
        if list {
            for entry in walk_files(&local) {
                println!("{}", entry.display());
            }
            continue;
        }
        eprintln!("syncing {part} -> {remote}");
        crate::command::push::run(
            client,
            Some(&s),
            &[local.to_string_lossy().into_owned()],
            &remote,
            crate::command::push::PushOpts {
                sync: true,
                compress: false,
            },
        )?;
    }
    Ok(())
}

/// Recursively list all files under a directory (for `sync -l`).
fn walk_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(p);
                }
            }
        }
    }
    out
}

pub fn keygen(file: &str) -> Result<()> {
    AuthKey::generate_to(Path::new(file))?;
    println!("wrote {file} and {file}.pub");
    Ok(())
}

// ---------------------------------------------------------------------------
// backup / restore
//
// Verified against official adb 1.0.41 wire captures (see docs):
//   * `backup: '-all' '-apk'\0`   -- single-quoted args separated by spaces
//   * `restore:\0`                -- no args; archive bytes follow
// `-f FILE` is a client-side option and is not sent to the device. The device needs GUI
// confirmation and would wait forever in automation, so reads time out; the `.ab` body is
// produced by the device-side backupmanager and passed through verbatim.
// ---------------------------------------------------------------------------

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
            let out = drain(stream);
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
