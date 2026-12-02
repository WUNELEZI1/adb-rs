//! ADB client: connects to the local `adb-rs` server (auto-starting it if
//! absent) and speaks the `host:` / `transport:` / device-service protocol.

use std::process::Command;

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::server::ADB_SERVER_PORT;
use crate::server::packet::{encode_local, read_local_message};

/// A connection to the local ADB server.
pub struct AdbClient {
    stream: Option<TcpStream>,
}

impl AdbClient {
    /// Connect to the local server, launching it if it is not already running.
    ///
    /// `debug` is forwarded to the spawned server child as `RUST_LOG` so the
    /// device-side USB/handshake logs are visible when `--debug` is passed to
    /// the client command.
    pub async fn connect(debug: bool) -> Result<Self> {
        let stream = match TcpStream::connect(("127.0.0.1", ADB_SERVER_PORT)).await {
            Ok(s) => s,
            Err(_) => {
                let exe = std::env::current_exe().context("locate current executable")?;
                // Launch our own binary in server mode.
                let mut cmd = Command::new(&exe);
                cmd.arg("server");
                if debug {
                    cmd.env("RUST_LOG", "adb_rs=debug");
                }
                // Detach the server from the client's console/process group so
                // that Ctrl-C on the foreground command does not also kill the
                // long-lived server. Unix: new session; Windows: a detached
                // process that does not attach to the parent console.
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    cmd.process_group(0);
                }
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    const DETACHED_PROCESS: u32 = 0x0000_0008;
                    cmd.creation_flags(DETACHED_PROCESS);
                }
                let _ = cmd.spawn();
                let mut last = None;
                let mut connected = None;
                for _ in 0..25 {
                    match TcpStream::connect(("127.0.0.1", ADB_SERVER_PORT)).await {
                        Ok(s) => {
                            connected = Some(s);
                            break;
                        }
                        Err(e) => {
                            last = Some(e);
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    }
                }
                connected.ok_or_else(|| {
                    anyhow::anyhow!(
                        "failed to start/connect adb server: {}",
                        last.map(|e| e.to_string()).unwrap_or_default()
                    )
                })?
            }
        };
        let mut client = Self {
            stream: Some(stream),
        };
        // Verify the daemon on 5037 is *our* server, not a foreign `adb.exe`.
        // Our client and Google's adb speak subtly different streams; talking to
        // the wrong daemon produces confusing "early eof" errors and misattributed
        // `devices` output. We probe a service only `adb-rs` answers.
        client.ensure_our_server().await?;
        Ok(client)
    }

    /// Confirm the connected daemon is `adb-rs` (not a foreign adb daemon).
    async fn ensure_our_server(&mut self) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(b"host:adb-rs")).await?;
        stream.flush().await?;
        let mut status = [0u8; 4];
        stream.read_exact(&mut status).await.context(
            "the daemon on port 5037 closed the connection — another adb daemon \
             (adb.exe) is likely occupying it",
        )?;
        if &status == b"OKAY" {
            // Our server answered the probe; consume its payload and continue.
            let _ = read_local_message(stream).await;
            Ok(())
        } else if &status == b"FAIL" {
            let _ = read_local_message(stream).await;
            #[cfg(windows)]
            let hint = "adb kill-server 或 taskkill /F /IM adb.exe";
            #[cfg(not(windows))]
            let hint = "adb kill-server 或 pkill -f 'adb.*server'";
            anyhow::bail!(
                "adb-rs server is not running — another adb daemon (adb.exe) is \
                 occupying port 5037. Stop it first (e.g. {hint}) so adb-rs can \
                 start its own server."
            )
        } else {
            anyhow::bail!("unexpected response from the daemon on port 5037")
        }
    }

    /// Send a `host:` command and return the OKAY payload (or fail).
    pub async fn host_command(&mut self, service: &str) -> Result<Vec<u8>> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(service.as_bytes())).await?;
        stream.flush().await?;
        let (ok, data) = read_status(stream).await?;
        if !ok {
            anyhow::bail!("adb: {}", String::from_utf8_lossy(&data));
        }
        Ok(data)
    }

    /// Select a device transport. After this, the socket expects exactly one
    /// device-service message, then switches to raw device streaming.
    pub async fn transport(&mut self, serial: &str) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream
            .write_all(&encode_local(format!("host:transport:{serial}").as_bytes()))
            .await?;
        stream.flush().await?;
        let mut s = [0u8; 4];
        stream
            .read_exact(&mut s)
            .await
            .context("adb server closed the connection unexpectedly (is another adb daemon occupying port 5037?)")?;
        if &s == b"OKAY" {
            Ok(())
        } else if &s == b"FAIL" {
            let msg = read_local_message(stream).await?;
            anyhow::bail!("adb: {}", String::from_utf8_lossy(&msg))
        } else {
            anyhow::bail!("adb: bad status from server")
        }
    }

    /// Send the device-service request (after [`transport`]). The socket then
    /// carries raw device bytes.
    pub async fn open_device_service(&mut self, service: &str) -> Result<()> {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(&encode_local(service.as_bytes())).await?;
        stream.flush().await?;
        Ok(())
    }

    /// Take ownership of the underlying socket (for raw proxying).
    pub fn take_stream(&mut self) -> TcpStream {
        self.stream.take().expect("stream already taken")
    }
}

/// Read a 4-byte status (`OKAY`/`FAIL`) and, for OKAY, the following payload.
async fn read_status(stream: &mut TcpStream) -> Result<(bool, Vec<u8>)> {
    let mut s = [0u8; 4];
    stream
        .read_exact(&mut s)
        .await
        .context("adb server closed the connection unexpectedly (is another adb daemon occupying port 5037?)")?;
    if &s == b"OKAY" {
        let data = read_local_message(stream).await?;
        Ok((true, data))
    } else if &s == b"FAIL" {
        let data = read_local_message(stream).await?;
        Ok((false, data))
    } else {
        anyhow::bail!("adb: bad status {:?}", s)
    }
}
