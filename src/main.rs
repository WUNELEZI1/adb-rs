//! `adb-rs` entry point: CLI parsing, routing, tracing, and graceful shutdown.

// The crate intentionally exposes a broad auth/transport API surface; some
// items are public building blocks that aren't yet wired into every code path.
#![allow(dead_code)]

mod auth;
mod client;
mod command;
mod device;
mod i18n;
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

    /// Enable verbose debug logging: USB enumeration, the transport handshake,
    /// and every bulk transfer. This is the same detail previously only
    /// reachable via the `RUST_LOG=debug` environment variable, exposed here as
    /// a flag for convenience. The verbosity is also forwarded to the server
    /// child process (spawned by the client) via `RUST_LOG` so the device-side
    /// logs are visible too.
    #[arg(long, global = true)]
    debug: bool,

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
    Shell {
        /// Terminal type to request (e.g. xterm, vt100).
        #[arg(long)]
        term: Option<String>,
        /// PTY width in columns.
        #[arg(long)]
        cols: Option<u16>,
        /// PTY height in rows.
        #[arg(long)]
        rows: Option<u16>,
        command: Vec<String>,
    },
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
    /// List a device directory (via the sync LIST protocol).
    Ls {
        /// Long format: mode, size, mtime.
        #[arg(long)]
        long: bool,
        /// Recurse into subdirectories.
        #[arg(short = 'R')]
        recursive: bool,
        remote: String,
    },
    /// Wait until a device matching KIND is online (device|usb|local).
    WaitForDevice {
        #[arg(value_name = "KIND", default_value = "device")]
        kind: String,
        /// Give up after this many seconds.
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Capture the device screen to a PNG file.
    Screencap { output: Option<String> },
    /// Send a command to the emulator console.
    Emu { command: Vec<String> },
    /// List debuggable Java process ids.
    Jdwp,
    /// Restart adbd listening on TCP on <port>.
    Tcpip { port: u16 },
    /// Device-side port forwarding (inverse of forward).
    Reverse {
        /// List current reverse forwards.
        #[arg(long)]
        list: bool,
        /// Remove a reverse forward by device-side spec (tcp:PORT).
        #[arg(long, value_name = "LOCAL")]
        remove: Option<String>,
        /// Remove all reverse forwards.
        #[arg(long)]
        remove_all: bool,
        /// Do not fail if the device-side port is already bound.
        #[arg(long)]
        no_rebind: bool,
        /// Device-side and host-side specs: tcp:PORT tcp:PORT.
        specs: Vec<String>,
    },
    /// Forward a local TCP port to a device port.
    Forward {
        /// List current forwards.
        #[arg(long)]
        list: bool,
        /// Remove a forward by local spec (tcp:PORT).
        #[arg(long, value_name = "LOCAL")]
        remove: Option<String>,
        /// Remove all forwards.
        #[arg(long)]
        remove_all: bool,
        /// Do not fail if the local port is already bound.
        #[arg(long)]
        no_rebind: bool,
        /// Local and remote specs: tcp:PORT tcp:PORT.
        specs: Vec<String>,
    },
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
    // 语言选择优先于一切输出：`--language <LANG>` 可出现在任意位置
    // （如 `adb-rs help --language zh-CN`），未指定时回退到环境变量。
    i18n::detect_env();
    let mut raw: Vec<String> = i18n::extract_from_args(std::env::args().collect());
    // 拦截 help/-h/--help：打印当前语言的完整帮助（绕过 clap 的静态英文帮助）。
    let wants_help = raw.iter().skip(1).any(|a| a == "-h" || a == "--help")
        || raw.get(1).map(|a| a == "help").unwrap_or(false);
    if wants_help {
        print!("{}", i18n::help());
        return Ok(());
    }
    // clap 从 argv[0] 开始解析；保持 argv[0] 不变。
    if raw.is_empty() {
        raw.push("adb-rs".to_string());
    }
    let cli = Cli::parse_from(raw);

    // `--debug` enables verbose logging for our own crate. We also export
    // `RUST_LOG` so the server child process spawned by `AdbClient` inherits
    // the same verbosity (the server runs in a separate process and would
    // otherwise stay at the default `info` level).
    let env_filter = if cli.debug {
        EnvFilter::new("adb_rs=debug")
    } else {
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"))
    };
    tracing_subscriber::fmt().with_env_filter(env_filter).init();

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
                    // Wake the monitor loop and the accept loop so they exit.
                    shutdown.notify_waiters();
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
                tracing::warn!(
                    "enumerate returned 0 ADB nodes (attempt {attempt}); retrying in 300ms"
                );
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            if devices.is_empty() {
                tracing::error!("no ADB USB devices found after retries");
                return Ok(());
            }
            tracing::info!(
                "found {} ADB USB device(s); trying each until one handshakes",
                devices.len()
            );
            let mut connected = None;
            for dev in &devices {
                tracing::info!(
                    "trying vid={:04x} pid={:04x} iface={}",
                    dev.vendor_id,
                    dev.product_id,
                    dev.iface
                );
                match transport::usb_transport::connect_usb(dev, auth.clone()).await {
                    Ok((conn, serial)) => {
                        // Probe the handshake with a bounded timeout so a decoy
                        // interface (one that opens but never speaks ADB) doesn't
                        // block forever; 20s also leaves room for the first-time
                        // on-device approval dialog.
                        match tokio::time::timeout(
                            std::time::Duration::from_secs(20),
                            conn.wait_ready(),
                        )
                        .await
                        {
                            Ok(()) => {
                                tracing::info!("handshake complete on serial={serial}");
                                connected = Some((conn, serial));
                                break;
                            }
                            Err(_) => {
                                tracing::warn!(
                                    "handshake did not complete on this interface; trying next"
                                );
                                drop(conn);
                            }
                        }
                    }
                    Err(e) => tracing::warn!("connect failed: {e:#}"),
                }
            }
            let (conn, _serial) = match connected {
                Some(x) => x,
                None => {
                    tracing::error!("no ADB USB device completed the handshake");
                    return Ok(());
                }
            };
            tracing::info!("running `echo handshake-ok` via shell");
            match conn.open_stream("shell:echo handshake-ok").await {
                Ok(mut stream) => {
                    let mut buf = Vec::new();
                    loop {
                        match tokio::time::timeout(std::time::Duration::from_secs(5), stream.read())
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
        other => {
            let mut client = client::AdbClient::connect(cli.debug).await?;
            match other {
                Commands::Devices => command::devices::run(&mut client).await?,
                Commands::Connect { target } => {
                    let data = client
                        .host_command(&format!("host:connect:{target}"))
                        .await?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Disconnect { target } => {
                    let t = target.unwrap_or_default();
                    let data = client.host_command(&format!("host:disconnect:{t}")).await?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Shell {
                    command,
                    term,
                    cols,
                    rows,
                } => {
                    command::shell::run(
                        &mut client,
                        cli.serial.as_deref(),
                        command,
                        term.as_deref(),
                        cols,
                        rows,
                    )
                    .await?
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
                Commands::Ls {
                    long,
                    recursive,
                    remote,
                } => {
                    let opts = command::ls::LsOpts { long, recursive };
                    command::ls::run(&mut client, cli.serial.as_deref(), &remote, opts).await?
                }
                Commands::WaitForDevice { kind, timeout } => {
                    let k = match kind.as_str() {
                        "device" => command::wait_for_device::WaitKind::Any,
                        "usb" => command::wait_for_device::WaitKind::Usb,
                        "local" => command::wait_for_device::WaitKind::Local,
                        other => {
                            anyhow::bail!("{}", i18n::tr("wait_kind_unknown", &[other]))
                        }
                    };
                    let t = timeout.map(std::time::Duration::from_secs);
                    command::wait_for_device::run(&mut client, k, t).await?
                }
                Commands::Screencap { output } => {
                    command::screencap::run(&mut client, cli.serial.as_deref(), output.as_deref())
                        .await?
                }
                Commands::Emu { command } => command::emu::run(&command).await?,
                Commands::Jdwp => command::jdwp::run(&mut client, cli.serial.as_deref()).await?,
                Commands::Tcpip { port } => {
                    command::tcpip::run(&mut client, cli.serial.as_deref(), port).await?
                }
                Commands::Reverse {
                    list,
                    remove,
                    remove_all,
                    no_rebind,
                    specs,
                } => {
                    use command::reverse::ReverseArgs;
                    let args = if list {
                        ReverseArgs::List
                    } else if let Some(local) = remove {
                        ReverseArgs::Remove(local)
                    } else if remove_all {
                        ReverseArgs::RemoveAll
                    } else {
                        if specs.len() != 2 {
                            anyhow::bail!("{}", i18n::t("usage_reverse"));
                        }
                        ReverseArgs::Forward {
                            local: specs[0].clone(),
                            remote: specs[1].clone(),
                            no_rebind,
                        }
                    };
                    command::reverse::run(&mut client, cli.serial.as_deref(), &args).await?
                }
                Commands::Forward {
                    list,
                    remove,
                    remove_all,
                    no_rebind,
                    specs,
                } => {
                    use command::forward::ForwardArgs;
                    let args = if list {
                        ForwardArgs::List
                    } else if let Some(local) = remove {
                        ForwardArgs::Remove(local)
                    } else if remove_all {
                        ForwardArgs::RemoveAll
                    } else {
                        if specs.len() != 2 {
                            anyhow::bail!("{}", i18n::t("usage_forward"));
                        }
                        ForwardArgs::Forward {
                            local: specs[0].clone(),
                            remote: specs[1].clone(),
                            no_rebind,
                        }
                    };
                    command::forward::run(&mut client, &args).await?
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
