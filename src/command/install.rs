//! `adb install <apk>` — push to /data/local/tmp then `pm install`.

use std::path::Path;

use crate::error::Result;
use std::io::Read;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::protocol::push::push_file;
use crate::protocol::shell::shell_service;

pub fn run(client: &mut AdbClient, serial: Option<&str>, apk: &str) -> Result<()> {
    // 与官方一致：本地先拒绝非 apk/apex，避免白推一次。
    let lower = apk.to_ascii_lowercase();
    if !(lower.ends_with(".apk") || lower.ends_with(".apex")) {
        crate::bail!("filename doesn't end .apk or .apex: {apk}");
    }
    let serial = resolve_serial(client, serial)?;
    let apk_name = Path::new(apk)
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_else(|| "app.apk".into());
    let remote = format!("/data/local/tmp/{apk_name}");

    // 1) Push the APK.
    client.transport(&serial)?;
    client.open_device_service("sync:")?;
    let mut stream = client.take_stream();
    push_file(&mut stream, Path::new(apk), &remote, |_| {})?;
    drop(stream);

    // 2) Install via `pm install -r`. Needs a fresh client connection.
    let mut client2 = AdbClient::connect(false)?;
    client2.transport(&serial)?;
    client2.open_device_service(&shell_service(
        &format!("pm install -r {remote}"),
        None,
        None,
        None,
    ))?;
    let stream2 = client2.take_stream();
    let mut cr = stream2;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match cr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    let text = String::from_utf8_lossy(&out).to_string();
    println!("{text}");
    // `pm install` 失败时仍以 0 退出并打印 "Failure [REASON]" / 异常栈；
    // 必须以输出判定成功，否则脚本会把失败当成功。
    if !text.contains("Success") {
        crate::bail!(
            "install failed: {}",
            text.lines()
                .find(|l| l.contains("Failure") || l.contains("Exception"))
                .unwrap_or("pm install did not report Success")
                .trim()
        );
    }
    Ok(())
}
