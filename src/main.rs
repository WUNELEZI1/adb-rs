//! `adb-rs` entry point: CLI parsing, routing, tracing, and graceful shutdown.

// The crate intentionally exposes a broad auth/transport API surface; some
// items are public building blocks that aren't yet wired into every code path.
#![allow(dead_code)]

mod auth;
mod error;
#[macro_use]
mod log;
mod cli;
mod client;
mod command;
mod console;
mod crypto;
mod device;
mod i18n;
mod pair;
mod progress;
mod protocol;
mod runtime;
mod server;
mod transport;
mod utils;
#[cfg(windows)]
mod winapi;

use std::sync::Arc;

use crate::cli::{Commands, parse_cli};
use crate::error::Result;
use crate::runtime::Notify;

use crate::auth::AuthKey;
use crate::device::DeviceManager;
use crate::utils::adb_key_path;

fn main() {
    if let Err(e) = run() {
        eprintln!("{} {}", crate::log::red("✗"), e);
        if crate::log::debug_enabled() {
            let mut src = e.source_chain();
            while let Some(cause) = src {
                eprintln!("  {} {cause}", crate::log::dim("caused by:"));
                src = std::error::Error::source(cause);
            }
        }
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // Language selection takes precedence over all output: `--language <LANG>` may appear anywhere
    // (e.g. `adb-rs help --language zh-CN`); falls back to the environment variable when omitted.
    i18n::detect_env();
    let mut raw: Vec<String> = i18n::extract_from_args(std::env::args().collect());
    // Intercept help/-h/--help: print the full help in the active language (bypassing clap's static English help).
    let wants_help = raw.iter().skip(1).any(|a| a == "-h" || a == "--help")
        || raw.get(1).map(|a| a == "help").unwrap_or(false);
    if wants_help {
        print!("{}", i18n::help());
        return Ok(());
    }
    // clap parses starting at argv[0]; keep argv[0] unchanged.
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

    // Report how long the command took. `server` and `usb-test` are long-lived
    // (they run until killed), so they are excluded. `push`/`pull` print their
    // own summary line with the elapsed time, so they are excluded too.
    let timed = !matches!(
        &cli.command,
        Commands::Server | Commands::UsbTest | Commands::Push { .. } | Commands::Pull { .. }
    );
    let mut timer = crate::progress::Elapsed::start("done");
    if !timed {
        timer = timer.silent();
    }

    match cli.command {
        Commands::Server => {
            let auth = Arc::new(AuthKey::load_or_generate(&adb_key_path())?);
            let manager = DeviceManager::new(auth);
            let shutdown = Arc::new(Notify::new());
            let server_shutdown = shutdown.clone();
            let server = std::thread::spawn(move || {
                if let Err(e) = server::run_server(manager, server_shutdown) {
                    crate::error!("server error: {e:#}");
                }
            });
            // Wait for `kill-server`; Ctrl-C uses the default handler (the process exits directly).
            shutdown.wait();
            crate::info!("kill-server received, shutting down");
            // The server thread exits on its own after seeing shutdown on the next poll cycle;
            // the main thread need not join (the process reaps it on exit).
            drop(server);
        }
        Commands::UsbTest => {
            let auth = Arc::new(AuthKey::load_or_generate(&adb_key_path())?);
            let mut devices = Vec::new();
            for attempt in 0..20 {
                devices = transport::usb_transport::enumerate_usb()?;
                if !devices.is_empty() {
                    break;
                }
                crate::warn!(
                    "enumerate returned 0 ADB nodes (attempt {attempt}); retrying in 300ms"
                );
                std::thread::sleep(std::time::Duration::from_millis(300));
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
                match transport::usb_transport::connect_usb(dev, auth.clone()) {
                    Ok((conn, serial)) => {
                        // Probe the handshake with a bounded timeout so a decoy
                        // interface (one that opens but never speaks ADB) doesn't
                        // block forever; 20s also leaves room for the first-time
                        // on-device approval dialog.
                        if conn.wait_ready_timeout(std::time::Duration::from_secs(20)) {
                            crate::info!("handshake complete on serial={serial}");
                            connected = Some((conn, serial));
                            break;
                        }
                        crate::warn!("handshake did not complete on this interface; trying next");
                        drop(conn);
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
            match conn.open_stream("shell:echo handshake-ok") {
                Ok(mut stream) => {
                    let mut buf = Vec::new();
                    while let Some(chunk) = stream.read() {
                        buf.extend_from_slice(&chunk);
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
        // `emu` connects directly to the emulator console (5554) and needs no local server;
        // handled before creating a client so it still works when port 5037 is taken by official adb.
        Commands::Emu { command } => command::emu::run(&command)?,
        Commands::Keygen { file } => command::keygen::run(&file)?,
        Commands::Mdns { check } => {
            if check {
                command::mdns::check()?
            } else {
                command::mdns::services()?
            }
        }
        Commands::Pair { args } => {
            if args.len() != 2 {
                crate::bail!("usage: adb-rs pair <host:port> <pairing-code>");
            }
            crate::pair::run(&args[0], &args[1])?;
        }
        other => {
            let mut client = client::AdbClient::connect(cli.debug)?;
            match other {
                Commands::Devices { long } => command::devices::run(&mut client, long)?,
                Commands::Connect { target } => {
                    // Official adb also prints the reason and exits 0 on connection failure.
                    let (_, data) = client.host_command_raw(&format!("host:connect:{target}"))?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Disconnect { target } => {
                    let t = target.unwrap_or_default();
                    let data = client.host_command(&format!("host:disconnect:{t}"))?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Shell {
                    command,
                    term,
                    cols,
                    rows,
                    pty,
                    no_pty,
                    no_stdin,
                    no_exit_code,
                    escape,
                } => command::shell::run(
                    &mut client,
                    cli.serial.as_deref(),
                    command,
                    command::shell::ShellOpts {
                        term,
                        cols,
                        rows,
                        // --cols/--rows imply a PTY (an extension of this implementation); -T disables it explicitly.
                        pty: (pty || cols.is_some() || rows.is_some()) && !no_pty,
                        no_stdin,
                        no_exit_code,
                        escape: escape.and_then(|s| s.as_bytes().first().copied()),
                    },
                )?,
                Commands::Push {
                    locals,
                    remote,
                    sync,
                    compress,
                    dry_run,
                } => command::push::run(
                    &mut client,
                    cli.serial.as_deref(),
                    &locals,
                    &remote,
                    command::push::PushOpts {
                        sync,
                        compress,
                        dry_run,
                    },
                )?,
                Commands::Pull {
                    remotes,
                    local,
                    preserve,
                    compress,
                } => command::pull::run(
                    &mut client,
                    cli.serial.as_deref(),
                    &remotes,
                    &local,
                    command::pull::PullOpts {
                        preserve_times: preserve,
                        compress,
                    },
                )?,
                Commands::Sync { list, partitions } => {
                    command::sync::run(&mut client, cli.serial.as_deref(), list, &partitions)?
                }
                Commands::Install { apk, opts } => {
                    command::install::run(&mut client, cli.serial.as_deref(), &apk, opts)?
                }
                Commands::InstallMultiple { apks, opts } => {
                    command::install::run_multiple(&mut client, cli.serial.as_deref(), &apks, opts)?
                }
                Commands::Uninstall { keep_data, package } => command::uninstall::run(
                    &mut client,
                    cli.serial.as_deref(),
                    keep_data,
                    &package,
                )?,
                Commands::ServerStatus => command::track::server_status(&mut client)?,
                Commands::TrackDevices { format } => {
                    command::track::track_devices(&mut client, format)?
                }
                Commands::TrackApp { binary } => {
                    command::track::track_app(&mut client, cli.serial.as_deref(), binary)?
                }
                Commands::GetState => command::host::get_state(&mut client, cli.serial.as_deref())?,
                Commands::GetSerialNo => {
                    command::host::get_serialno(&mut client, cli.serial.as_deref())?
                }
                Commands::GetDevPath => {
                    command::host::get_devpath(&mut client, cli.serial.as_deref())?
                }
                Commands::StartServer => command::host::start_server(&mut client)?,
                Commands::Remount { force } => {
                    command::remount::run(&mut client, cli.serial.as_deref(), force)?
                }
                Commands::DisableVerity => {
                    command::remount::verity(&mut client, cli.serial.as_deref(), true)?
                }
                Commands::EnableVerity => {
                    command::remount::verity(&mut client, cli.serial.as_deref(), false)?
                }
                Commands::Bugreport { path } => {
                    command::bugreport::run(&mut client, cli.serial.as_deref(), path.as_deref())?
                }
                Commands::Usb => command::host::usb(&mut client)?,
                Commands::Reconnect { target } => {
                    command::host::reconnect(&mut client, target.as_deref())?
                }
                Commands::Attach => command::host::attach(&mut client)?,
                Commands::Detach => command::host::detach(&mut client)?,
                Commands::Sideload { file } => {
                    command::sideload::run(&mut client, cli.serial.as_deref(), &file)?
                }
                Commands::Backup { args } => {
                    command::backup::backup(&mut client, cli.serial.as_deref(), &args)?
                }
                Commands::Restore { args } => {
                    command::backup::restore(&mut client, cli.serial.as_deref(), &args)?
                }
                Commands::Reboot { mode } => {
                    command::reboot::run(&mut client, cli.serial.as_deref(), mode.as_deref())?
                }
                Commands::Logcat => command::logcat::run(&mut client, cli.serial.as_deref())?,
                Commands::Ls {
                    long,
                    recursive,
                    remote,
                } => {
                    let opts = command::ls::LsOpts { long, recursive };
                    command::ls::run(&mut client, cli.serial.as_deref(), &remote, opts)?
                }
                Commands::WaitForDevice { kind, timeout } => {
                    let k = match kind.as_str() {
                        "device" => command::wait_for_device::WaitKind::Any,
                        "usb" => command::wait_for_device::WaitKind::Usb,
                        "local" => command::wait_for_device::WaitKind::Local,
                        other => {
                            crate::bail!("{}", i18n::text_args("wait_kind_unknown", &[other]))
                        }
                    };
                    let t = timeout.map(std::time::Duration::from_secs);
                    command::wait_for_device::run(&mut client, k, t)?
                }
                Commands::Screencap { output } => {
                    command::screencap::run(&mut client, cli.serial.as_deref(), output.as_deref())?
                }
                // Emu / Keygen are handled before the client is created.
                Commands::Emu { .. } => unreachable!(),
                Commands::Keygen { .. } => unreachable!(),
                Commands::Mdns { .. } => unreachable!(),
                Commands::Pair { .. } => unreachable!(),
                Commands::Jdwp => command::jdwp::run(&mut client, cli.serial.as_deref())?,
                Commands::Tcpip { port } => {
                    command::tcpip::run(&mut client, cli.serial.as_deref(), port)?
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
                            crate::bail!("{}", i18n::text("usage_reverse"));
                        }
                        ReverseArgs::Forward {
                            local: specs[0].clone(),
                            remote: specs[1].clone(),
                            no_rebind,
                        }
                    };
                    command::reverse::run(&mut client, cli.serial.as_deref(), &args)?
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
                            crate::bail!("{}", i18n::text("usage_forward"));
                        }
                        ForwardArgs::Forward {
                            local: specs[0].clone(),
                            remote: specs[1].clone(),
                            no_rebind,
                        }
                    };
                    command::forward::run(&mut client, cli.serial.as_deref(), &args)?
                }
                Commands::Root => command::root::run(&mut client, cli.serial.as_deref(), false)?,
                Commands::Unroot => command::root::run(&mut client, cli.serial.as_deref(), true)?,
                Commands::ExecOut { command } => {
                    command::exec::run(&mut client, cli.serial.as_deref(), command)?
                }
                Commands::KillServer => {
                    let data = client.host_command("host:kill")?;
                    print!("{}", String::from_utf8_lossy(&data));
                }
                Commands::Server | Commands::UsbTest => unreachable!(),
            }
        }
    }
    if timed {
        timer.report();
    }
    Ok(())
}
