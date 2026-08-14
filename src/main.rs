//! `adb-rs` entry point: CLI parsing, routing, tracing, and graceful shutdown.

// The crate intentionally exposes a broad auth/transport API surface; some
// items are public building blocks that aren't yet wired into every code path.
#![allow(dead_code)]

mod auth;
mod client;
mod command;
mod device;
mod protocol;
mod server;
mod transport;
mod utils;

use std::sync::Arc;

use anyhow::Result;
use clap::{Parser, Subcommand};
use tokio::sync::Notify;
use tracing_subscriber::EnvFilter;

use crate::auth::AuthKey;
use crate::device::DeviceManager;
use crate::utils::adb_key_path;

#[derive(Parser)]
#[command(name = "adb-rs", version, about = "Pure-Rust ADB client & server")]
struct Cli {
    /// Target device serial (equivalent to `adb -s <serial>`).
    #[arg(short = 's', long, global = true)]
    serial: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List connected devices.
    Devices,
    /// Connect to a TCP device (host:port).
    Connect { target: String },
    /// Disconnect a TCP device (host:port) or all.
    Disconnect { target: Option<String> },
    /// Run a shell command on the device (or an interactive shell).
    Shell { command: Vec<String> },
    /// Push a local file to the device.
    Push { local: String, remote: String },
    /// Pull a file from the device.
    Pull { remote: String, local: String },
    /// Install an APK.
    Install { apk: String },
    /// Reboot the device.
    Reboot { mode: Option<String> },
    /// Stream device logcat.
    Logcat,
    /// Forward a local TCP port to a device port.
    Forward { local: String, remote: String },
    /// Restart adbd as root.
    Root,
    /// Restart adbd, dropping root privileges.
    Unroot,
    /// Run a command and stream raw binary output.
    ExecOut { command: Vec<String> },
    /// Stop the adb-rs server.
    KillServer,
    /// (Internal) Run the adb-rs server. Not intended for direct use.
    #[command(hide = true)]
    Server,
    /// (Internal) Connect to the first ADB USB device and run the transport
    /// handshake in-process (no TCP server). Diagnostic only.
    #[command(hide = true)]
    UsbTest,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Server => {
            let auth = Arc::new(AuthKey::load_or_generate(&adb_key_path())?);
            let manager = DeviceManager::new(auth);
            let shutdown = Arc::new(Notify::new());
            let server_shutdown = shutdown.clone();
            let server = tokio::spawn(async move {
                if let Err(e) = server::run_server(manager, server_shutdown).await {
                    tracing::error!("server error: {e:#}");
                }
            });
            // Exit on either Ctrl-C or a `kill-server` request.
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    tracing::info!("ctrl-c received, shutting down");
                }
                _ = shutdown.notified() => {
                    tracing::info!("kill-server received, shutting down");
                }
            }
            server.abort();
        }
        Commands::UsbTest => {
            let auth = Arc::new(AuthKey::load_or_generate(&adb_key_path())?);
            let mut devices = Vec::new();
            for attempt in 0..20 {
                devices = transport::usb_transport::enumerate_usb().await?;
                if !devices.is_empty() {
                    break;
                }
                tracing::warn!("enumerate returned 0 ADB nodes (attempt {attempt}); retrying in 300ms");
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            if devices.is_empty() {
                tracing::error!("no ADB USB devices found after retries");
                return Ok(());
            }
            tracing::info!("found {} ADB USB device(s); connecting first", devices.len());
            let dev = &devices[0];
            match transport::usb_transport::connect_usb(dev, auth).await {
                Ok((conn, serial)) => {
                    tracing::info!("opened device; serial={serial}; waiting for handshake");
                    conn.wait_ready().await;
                    tracing::info!("handshake complete; running `echo handshake-ok` via shell");
                    match conn.open_stream("shell:echo handshake-ok").await {
                        Ok(mut stream) => {
                            let mut buf = Vec::new();
                            loop {
                                match tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    stream.read(),
                                )
                                .await
                                {
                                    Ok(Some(chunk)) => buf.extend_from_slice(&chunk),
                                    Ok(None) => break,
                                    Err(_) => {
                                        tracing::warn!("shell read timed out");
                                        break;
                                    }
                                }
                            }
                            tracing::info!(
                                "shell output: {:?}",
                                String::from_utf8_lossy(&buf).trim_end()
                            );
                        }
                        Err(e) => tracing::error!("open_stream failed: {e:#}"),
                    }
                    drop(conn);
                }
                Err(e) => tracing::error!("connect/handshake failed: {e:#}"),
            }
        }
        other => {
            let mut client = client::AdbClient::connect().await?;
            match other {
                Commands::Devices => command::devices::run(&mut client).await?,
                Commands::Connect { target } => {
                    let data = client.host_command(&format!("host:connect:{target}")).await?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Disconnect { target } => {
                    let t = target.unwrap_or_default();
                    let data = client.host_command(&format!("host:disconnect:{t}")).await?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Shell { command } => {
                    command::shell::run(&mut client, cli.serial.as_deref(), command).await?
                }
                Commands::Push { local, remote } => {
                    command::push::run(&mut client, cli.serial.as_deref(), &local, &remote).await?
                }
                Commands::Pull { remote, local } => {
                    command::pull::run(&mut client, cli.serial.as_deref(), &remote, &local).await?
                }
                Commands::Install { apk } => {
                    command::install::run(&mut client, cli.serial.as_deref(), &apk).await?
                }
                Commands::Reboot { mode } => {
                    command::reboot::run(&mut client, cli.serial.as_deref(), mode.as_deref())
                        .await?
                }
                Commands::Logcat => {
                    command::logcat::run(&mut client, cli.serial.as_deref()).await?
                }
                Commands::Forward { local, remote } => {
                    command::forward::run(&mut client, &local, &remote).await?
                }
                Commands::Root => {
                    command::root::run(&mut client, cli.serial.as_deref(), false).await?
                }
                Commands::Unroot => {
                    command::root::run(&mut client, cli.serial.as_deref(), true).await?
                }
                Commands::ExecOut { command } => {
                    command::exec::run(&mut client, cli.serial.as_deref(), command).await?
                }
                Commands::KillServer => {
                    let data = client.host_command("host:kill").await?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Server | Commands::UsbTest => unreachable!(),
            }
        }
    }
    Ok(())
}
