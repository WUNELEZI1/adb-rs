//! `adb-rs` entry point: CLI parsing, routing, tracing, and graceful shutdown.

// The crate intentionally exposes a broad auth/transport API surface; some
// items are public building blocks that aren't yet wired into every code path.
#![allow(dead_code)]

mod auth;
mod error;
#[macro_use]
mod log;
mod client;
mod command;
mod device;
mod i18n;
mod protocol;
mod server;
mod transport;
mod utils;
#[cfg(windows)]
mod winapi;

use std::sync::Arc;

use crate::error::Result;
use tokio::sync::Notify;

use crate::auth::AuthKey;
use crate::device::DeviceManager;
use crate::utils::adb_key_path;

/// Parsed command line (hand-written parser; no clap dependency).
pub struct Cli {
    serial: Option<String>,
    debug: bool,
    command: Commands,
}

/// Every subcommand supported by the CLI.
pub enum Commands {
    Devices,
    Connect {
        target: String,
    },
    Disconnect {
        target: Option<String>,
    },
    Shell {
        term: Option<String>,
        cols: Option<u16>,
        rows: Option<u16>,
        command: Vec<String>,
    },
    Push {
        local: String,
        remote: String,
    },
    Pull {
        remote: String,
        local: String,
    },
    Install {
        apk: String,
    },
    Reboot {
        mode: Option<String>,
    },
    Logcat,
    Ls {
        long: bool,
        recursive: bool,
        remote: String,
    },
    WaitForDevice {
        kind: String,
        timeout: Option<u64>,
    },
    Screencap {
        output: Option<String>,
    },
    Emu {
        command: Vec<String>,
    },
    Jdwp,
    Tcpip {
        port: u16,
    },
    Reverse {
        list: bool,
        remove: Option<String>,
        remove_all: bool,
        no_rebind: bool,
        specs: Vec<String>,
    },
    Forward {
        list: bool,
        remove: Option<String>,
        remove_all: bool,
        no_rebind: bool,
        specs: Vec<String>,
    },
    Root,
    Unroot,
    ExecOut {
        command: Vec<String>,
    },
    KillServer,
    /// (Internal) Run the adb-rs server.
    Server,
    /// (Internal) Handshake with the first USB device in-process (diagnostic).
    UsbTest,
}

/// Options that consume the following token as their value.
const VALUE_OPTIONS: &[&str] = &["--term", "--cols", "--rows", "--timeout", "--remove"];

struct SubArgs {
    positional: Vec<String>,
    options: Vec<(String, Option<String>)>,
}

impl SubArgs {
    fn has(&self, names: &[&str]) -> bool {
        self.options
            .iter()
            .any(|(k, _)| names.contains(&k.as_str()))
    }

    fn value(&self, names: &[&str]) -> Option<String> {
        self.options
            .iter()
            .find(|(k, _)| names.contains(&k.as_str()))
            .and_then(|(_, v)| v.clone())
    }
}

/// Split a subcommand's arguments. Option parsing stops at the first positional
/// token so that `shell ls -l` passes `-l` through to the device untouched.
fn split_sub_args(rest: &[String]) -> SubArgs {
    let mut out = SubArgs {
        positional: Vec::new(),
        options: Vec::new(),
    };
    let mut i = 0;
    let mut passthrough = false;
    while i < rest.len() {
        let a = &rest[i];
        if !passthrough && a == "--" {
            passthrough = true;
            i += 1;
            continue;
        }
        if !passthrough && a.starts_with("--") {
            if let Some((k, v)) = a.split_once('=') {
                out.options.push((k.to_string(), Some(v.to_string())));
            } else if VALUE_OPTIONS.contains(&a.as_str()) {
                let v = rest.get(i + 1).cloned();
                out.options.push((a.clone(), v));
                i += 1;
            } else {
                out.options.push((a.clone(), None));
            }
            i += 1;
            continue;
        }
        if !passthrough && a.starts_with('-') && a.len() > 1 && a != "-" {
            out.options.push((a.clone(), None));
            i += 1;
            continue;
        }
        passthrough = true;
        out.positional.push(a.clone());
        i += 1;
    }
    out
}

fn need(args: &SubArgs, idx: usize, name: &str, usage: &str) -> Result<String> {
    args.positional
        .get(idx)
        .cloned()
        .ok_or_else(|| crate::anyhow!("{}", i18n::tr("missing_arg", &[usage, name])))
}

fn opt_u16(args: &SubArgs, name: &str) -> Result<Option<u16>> {
    match args.value(&[name]) {
        None => Ok(None),
        Some(v) => v
            .parse::<u16>()
            .map(Some)
            .map_err(|_| crate::anyhow!("invalid value for {name}: {v}")),
    }
}

fn parse_cli(raw: &[String]) -> Result<Cli> {
    let mut serial: Option<String> = None;
    let mut debug = false;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 1;
    while i < raw.len() {
        let a = &raw[i];
        match a.as_str() {
            "-s" | "--serial" => {
                serial = raw.get(i + 1).cloned();
                i += 2;
                continue;
            }
            "--debug" | "-d" => {
                debug = true;
                i += 1;
                continue;
            }
            "-v" | "--version" => {
                println!("adb-rs {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => {}
        }
        if let Some(v) = a.strip_prefix("--serial=") {
            serial = Some(v.to_string());
            i += 1;
            continue;
        }
        rest.push(a.clone());
        i += 1;
    }

    let Some(name) = rest.first().cloned() else {
        print!("{}", i18n::help());
        std::process::exit(0);
    };
    let args = split_sub_args(&rest[1..]);
    let p = &args.positional;

    let command = match name.as_str() {
        "devices" | "device" => Commands::Devices,
        "connect" => Commands::Connect {
            target: need(&args, 0, "host:port", "connect")?,
        },
        "disconnect" => Commands::Disconnect {
            target: p.first().cloned(),
        },
        "shell" => Commands::Shell {
            term: args.value(&["--term"]),
            cols: opt_u16(&args, "--cols")?,
            rows: opt_u16(&args, "--rows")?,
            command: p.clone(),
        },
        "push" => Commands::Push {
            local: need(&args, 0, "local", "push")?,
            remote: need(&args, 1, "remote", "push")?,
        },
        "pull" => Commands::Pull {
            remote: need(&args, 0, "remote", "pull")?,
            local: need(&args, 1, "local", "pull")?,
        },
        "install" => Commands::Install {
            apk: need(&args, 0, "apk", "install")?,
        },
        "reboot" => Commands::Reboot {
            mode: p.first().cloned(),
        },
        "logcat" => Commands::Logcat,
        "ls" => Commands::Ls {
            long: args.has(&["--long", "-l"]),
            recursive: args.has(&["-R", "--recursive"]),
            remote: need(&args, 0, "remote", "ls")?,
        },
        "wait-for-device" | "wait-for-any-device" => Commands::WaitForDevice {
            kind: p.first().cloned().unwrap_or_else(|| "device".to_string()),
            timeout: match args.value(&["--timeout"]) {
                None => None,
                Some(v) => Some(
                    v.parse::<u64>()
                        .map_err(|_| crate::anyhow!("invalid --timeout: {v}"))?,
                ),
            },
        },
        "screencap" => Commands::Screencap {
            output: p.first().cloned(),
        },
        "emu" => Commands::Emu { command: p.clone() },
        "jdwp" => Commands::Jdwp,
        "tcpip" => Commands::Tcpip {
            port: need(&args, 0, "port", "tcpip")?
                .parse::<u16>()
                .map_err(|_| crate::anyhow!("invalid port"))?,
        },
        "reverse" => Commands::Reverse {
            list: args.has(&["--list", "-l"]),
            remove: args.value(&["--remove"]),
            remove_all: args.has(&["--remove-all"]),
            no_rebind: args.has(&["--no-rebind"]),
            specs: p.clone(),
        },
        "forward" => Commands::Forward {
            list: args.has(&["--list", "-l"]),
            remove: args.value(&["--remove"]),
            remove_all: args.has(&["--remove-all"]),
            no_rebind: args.has(&["--no-rebind"]),
            specs: p.clone(),
        },
        "root" => Commands::Root,
        "unroot" => Commands::Unroot,
        "exec-out" => Commands::ExecOut { command: p.clone() },
        "kill-server" => Commands::KillServer,
        "server" => Commands::Server,
        "usb-test" => Commands::UsbTest,
        "help" => {
            print!("{}", i18n::help());
            std::process::exit(0);
        }
        other => {
            return Err(crate::anyhow!("unknown command: {other}"));
        }
    };

    Ok(Cli {
        serial,
        debug,
        command,
    })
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
    let cli = match parse_cli(&raw) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("adb: {e}");
            print!("{}", i18n::help());
            std::process::exit(1);
        }
    };

    // `--debug` enables verbose logging for our own crate. We also export
    // `RUST_LOG` so the server child process spawned by `AdbClient` inherits
    // the same verbosity (the server runs in a separate process and would
    // otherwise stay at the default `info` level).
    crate::log::init(cli.debug);

    match cli.command {
        Commands::Server => {
            let auth = Arc::new(AuthKey::load_or_generate(&adb_key_path())?);
            let manager = DeviceManager::new(auth);
            let shutdown = Arc::new(Notify::new());
            let server_shutdown = shutdown.clone();
            let server = tokio::spawn(async move {
                if let Err(e) = server::run_server(manager, server_shutdown).await {
                    crate::error!("server error: {e:#}");
                }
            });
            // Exit on either Ctrl-C or a `kill-server` request.
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    crate::info!("ctrl-c received, shutting down");
                    // Wake the monitor loop and the accept loop so they exit.
                    shutdown.notify_waiters();
                }
                _ = shutdown.notified() => {
                    crate::info!("kill-server received, shutting down");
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
                crate::warn!(
                    "enumerate returned 0 ADB nodes (attempt {attempt}); retrying in 300ms"
                );
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            if devices.is_empty() {
                crate::error!("no ADB USB devices found after retries");
                return Ok(());
            }
            crate::info!(
                "found {} ADB USB device(s); trying each until one handshakes",
                devices.len()
            );
            let mut connected = None;
            for dev in &devices {
                crate::info!(
                    "trying vid={:04x} pid={:04x}",
                    dev.vendor_id,
                    dev.product_id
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
                                crate::info!("handshake complete on serial={serial}");
                                connected = Some((conn, serial));
                                break;
                            }
                            Err(_) => {
                                crate::warn!(
                                    "handshake did not complete on this interface; trying next"
                                );
                                drop(conn);
                            }
                        }
                    }
                    Err(e) => crate::warn!("connect failed: {e:#}"),
                }
            }
            let (conn, _serial) = match connected {
                Some(x) => x,
                None => {
                    crate::error!("no ADB USB device completed the handshake");
                    return Ok(());
                }
            };
            crate::info!("running `echo handshake-ok` via shell");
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
                                crate::warn!("shell read timed out");
                                break;
                            }
                        }
                    }
                    crate::info!(
                        "shell output: {:?}",
                        String::from_utf8_lossy(&buf).trim_end()
                    );
                }
                Err(e) => crate::error!("open_stream failed: {e:#}"),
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
                            crate::bail!("{}", i18n::tr("wait_kind_unknown", &[other]))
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
                            crate::bail!("{}", i18n::t("usage_reverse"));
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
                            crate::bail!("{}", i18n::t("usage_forward"));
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

#[cfg(test)]
mod cli_tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli> {
        let mut raw: Vec<String> = vec!["adb-rs".to_string()];
        raw.extend(args.iter().map(|s| s.to_string()));
        parse_cli(&raw)
    }

    #[test]
    fn devices_and_global_serial() {
        let c = parse(&["-s", "ABC123", "devices"]).unwrap();
        assert_eq!(c.serial.as_deref(), Some("ABC123"));
        assert!(!c.debug);
        assert!(matches!(c.command, Commands::Devices));
    }

    #[test]
    fn global_serial_after_subcommand() {
        let c = parse(&["devices", "-s", "X"]).unwrap();
        assert_eq!(c.serial.as_deref(), Some("X"));
    }

    #[test]
    fn shell_passes_flags_through() {
        // shell 之后的 -l 必须原样交给设备，而不是被本地解析。
        let c = parse(&["shell", "ls", "-l", "/sdcard"]).unwrap();
        match c.command {
            Commands::Shell { command, .. } => {
                assert_eq!(command, vec!["ls", "-l", "/sdcard"]);
            }
            _ => panic!("expected shell"),
        }
    }

    #[test]
    fn shell_terminal_options() {
        let c = parse(&["shell", "--term", "xterm", "--cols", "120", "--rows", "40"]).unwrap();
        match c.command {
            Commands::Shell {
                term, cols, rows, ..
            } => {
                assert_eq!(term.as_deref(), Some("xterm"));
                assert_eq!(cols, Some(120));
                assert_eq!(rows, Some(40));
            }
            _ => panic!("expected shell"),
        }
    }

    #[test]
    fn push_pull_install_require_args() {
        assert!(matches!(
            parse(&["push", "a", "b"]).unwrap().command,
            Commands::Push { .. }
        ));
        assert!(parse(&["push", "a"]).is_err());
        assert!(matches!(
            parse(&["pull", "r", "l"]).unwrap().command,
            Commands::Pull { .. }
        ));
        assert!(parse(&["install"]).is_err());
    }

    #[test]
    fn ls_flags_and_recursive() {
        let c = parse(&["ls", "--long", "-R", "/data"]).unwrap();
        match c.command {
            Commands::Ls {
                long,
                recursive,
                remote,
            } => {
                assert!(long && recursive);
                assert_eq!(remote, "/data");
            }
            _ => panic!("expected ls"),
        }
    }

    #[test]
    fn wait_for_device_with_timeout() {
        let c = parse(&["wait-for-device", "--timeout", "30"]).unwrap();
        match c.command {
            Commands::WaitForDevice { kind, timeout } => {
                assert_eq!(kind, "device");
                assert_eq!(timeout, Some(30));
            }
            _ => panic!("expected wait-for-device"),
        }
    }

    #[test]
    fn forward_and_reverse_variants() {
        match parse(&["forward", "--list"]).unwrap().command {
            Commands::Forward { list, .. } => assert!(list),
            _ => panic!(),
        }
        match parse(&["forward", "tcp:1234", "tcp:5678"]).unwrap().command {
            Commands::Forward { specs, .. } => {
                assert_eq!(specs, vec!["tcp:1234", "tcp:5678"]);
            }
            _ => panic!(),
        }
        match parse(&["reverse", "--remove", "tcp:1"]).unwrap().command {
            Commands::Reverse { remove, .. } => assert_eq!(remove.as_deref(), Some("tcp:1")),
            _ => panic!(),
        }
    }

    #[test]
    fn tcpip_port_is_parsed() {
        match parse(&["tcpip", "5555"]).unwrap().command {
            Commands::Tcpip { port } => assert_eq!(port, 5555),
            _ => panic!(),
        }
        assert!(parse(&["tcpip", "70000"]).is_err());
    }

    #[test]
    fn unknown_command_is_rejected() {
        assert!(parse(&["bogus"]).is_err());
    }

    #[test]
    fn debug_flag_anywhere() {
        assert!(parse(&["--debug", "devices"]).unwrap().debug);
        assert!(parse(&["devices", "--debug"]).unwrap().debug);
    }
}
