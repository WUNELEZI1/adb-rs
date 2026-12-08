//! 与官方 adb 对齐的其余子命令：get-state / get-serialno / get-devpath /
//! start-server / usb / reconnect / attach / detach / remount / verity /
//! uninstall / bugreport / sideload / keygen。

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;

use crate::auth::AuthKey;
use crate::client::AdbClient;
use crate::command::{resolve_serial, shell_exec};
use crate::error::{Context, Result};

/// 读空一个已接管的服务流。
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

/// 打开一个只管输出的设备服务（remount / verity）。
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
    // 能构造出 AdbClient 就说明 server 已在运行（必要时自动拉起）。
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
    // `bugreportz -p` 只生成文件并返回 "OK:/path"，比直接消费 `bugreport:`
    // 服务的流式 zip 简单可靠。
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
    // 生成完就删掉设备上的副本（官方也会清理）。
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

    // 设备不在 sideload 模式时，adbd 会立刻关闭/回 FAIL。先做一次带超时的
    // 窥探：读到 EOF 或 FAIL 就报错，超时则说明设备已在接收数据。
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
    eprintln!("\nsideload complete ({total} bytes)");
    let text = String::from_utf8_lossy(&out);
    if !text.trim().is_empty() {
        print!("{text}");
    }
    Ok(())
}

/// `adb sync [-l] [partition...]`：把 `$ANDROID_PRODUCT_OUT/<partition>`
/// 同步到设备的 `/<partition>`（`sync` 语义即 push --sync）。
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
            crate::command::push::PushOpts { sync: true },
        )?;
    }
    Ok(())
}

/// 递归列出目录下的所有文件（供 `sync -l`）。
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
// 抓官方 adb 1.0.41 的 wire 确认（见 docs）：
//   * `backup: '-all' '-apk'\0`   —— 参数用单引号包裹、空格分隔
//   * `restore:\0`                —— 无参数，归档字节随后写入
// `-f FILE` 是客户端本地选项，不发给设备。设备端需要 GUI 确认，自动化环境
// 可能一直等待，因此读响应设超时；`.ab` 内容由设备端 backupmanager 生成，
// 客户端只做字节透传，不解析格式。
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

/// 解析 `backup` 的原始参数，返回 (本地输出文件, 服务串参数列表)。
/// 与官方一致：无 `-all/-shared` 且无包名时报错。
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
            // 官方把 flag 原样（含前导 `-`）用单引号包裹发给设备。
            params.push(a.clone());
        } else if a.starts_with('-') {
            crate::bail!("backup: unknown option {a}");
        } else {
            // 包名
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
        // 官方 `adb backup` 无 -f 时默认写到当前目录 backup.ab。
        file = "backup.ab".to_string();
    }
    Ok((file, params))
}

/// 把参数渲染成官方 wire 格式：`'-all' '-apk'`，特殊字符用反斜杠转义。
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

    // 设备端需要用户在屏幕上确认。若未确认/不支持，adbd 会立刻回 FAIL 并关闭；
    // 若已确认，则直接推送 .ab 字节流。用一次带超时的窥探区分两种情况。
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
            // 已确认：peek 到的就是 .ab 数据开头，继续写完整个文件。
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
            eprintln!("backup complete ({total} bytes) -> {file}");
            Ok(())
        }
        Err(_) => {
            // 超时：设备正在等待 GUI 确认，按官方行为提示用户。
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

    // 与 backup 同理：设备需 GUI 确认。先窥探一次，避免把 FAIL 文本写进归档。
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
            // 设备已就绪（可能回了 OKAY 或直接接收），把归档字节写入。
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
            eprintln!("restore complete ({total} bytes)");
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
        // 与官方 wire 抓取一致：`backup: '-all' '-apk'`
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
