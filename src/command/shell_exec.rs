//! Run one device command and capture stdout/stderr/exit code (Shell v2).
//!
//! Reused by subcommands such as `uninstall` / `install-multiple` / `bugreport` that need to
//! run a command and read the result, avoiding duplicated frame codecs.

use std::io::{Read, Write};

use crate::client::AdbClient;
use crate::error::Result;
use crate::protocol::shell_v2::{ShellV2Id, encode_message, read_frames};

/// Execute `command` on the given device, optionally feeding `stdin`.
///
/// Returns `(stdout, stderr, exit_code)`; 255 when the device provides no exit code (AOSP convention).
pub fn capture(
    client: &mut AdbClient,
    serial: &str,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
    // Legacy devices (no shell_v2 feature) use the `shell:` service: stdout/stderr are mixed
    // and there is no exit code, so 255 is used (callers usually inspect stdout only).
    if !client.device_has_feature(serial, "shell_v2") {
        return capture_v1(client, serial, command, stdin);
    }
    client.transport(serial)?;
    // `raw` tells the device not to allocate a PTY, returning bytes verbatim.
    client.open_device_service(&format!("shell,v2,raw:{command}"))?;
    let stream = client.take_stream();
    let mut wr = stream.try_clone()?;
    let mut rd = stream;

    if let Some(data) = stdin
        && !data.is_empty()
    {
        wr.write_all(&encode_message(ShellV2Id::Stdin, data))?;
    }
    wr.write_all(&encode_message(ShellV2Id::CloseStdin, &[]))?;
    let _ = wr.flush();

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut code = None;
    read_frames(&mut rd, |frame| match frame.id {
        ShellV2Id::Stdout => out.extend_from_slice(&frame.payload),
        ShellV2Id::Stderr => err.extend_from_slice(&frame.payload),
        ShellV2Id::Exit => code = frame.payload.first().map(|b| i32::from(*b)),
        _ => {}
    })?;
    Ok((out, err, code.unwrap_or(255)))
}

/// v1 fallback: raw `shell:<cmd>` stream with mixed stdout/stderr and no exit code.
fn capture_v1(
    client: &mut AdbClient,
    serial: &str,
    command: &str,
    stdin: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>, i32)> {
    client.transport(serial)?;
    client.open_device_service(&format!("shell:{command}"))?;
    let mut stream = client.take_stream();
    if let Some(data) = stdin
        && !data.is_empty()
    {
        stream.write_all(data)?;
    }
    // Shut down the write half so the device sees EOF on stdin (v1 has no CloseStdin frame).
    let _ = stream.shutdown(std::net::Shutdown::Write);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
        }
    }
    Ok((out, Vec::new(), 255))
}

/// Execute and return stdout text; a non-zero exit code is an error (message includes stderr).
pub fn capture_ok(client: &mut AdbClient, serial: &str, command: &str) -> Result<String> {
    let (out, err, code) = capture(client, serial, command, None)?;
    if code != 0 {
        let msg = String::from_utf8_lossy(&err);
        let msg = msg.trim();
        crate::bail!(
            "`{command}` failed (exit {code}){}",
            if msg.is_empty() {
                String::new()
            } else {
                format!(": {msg}")
            }
        );
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}
