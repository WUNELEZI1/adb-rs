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
