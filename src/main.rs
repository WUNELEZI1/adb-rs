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
mod console;
mod crypto;
mod device;
mod i18n;
mod pair;
mod progress;
mod protocol;
mod rt;
mod server;
mod transport;
mod utils;
#[cfg(windows)]
mod winapi;

use std::sync::Arc;

use crate::error::Result;
use crate::rt::Notify;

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
    Devices {
        long: bool,
    },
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
        pty: bool,
        no_pty: bool,
        no_stdin: bool,
        no_exit_code: bool,
        escape: Option<String>,
        command: Vec<String>,
    },
    Push {
        locals: Vec<String>,
        remote: String,
        sync: bool,
        compress: bool,
    },
    Pull {
        remotes: Vec<String>,
        local: String,
        preserve: bool,
        compress: bool,
    },
    Sync {
        list: bool,
        partitions: Vec<String>,
    },
    Install {
        apk: String,
        opts: command::install::InstallOpts,
    },
    InstallMultiple {
        apks: Vec<String>,
        opts: command::install::InstallOpts,
    },
    Uninstall {
        keep_data: bool,
        package: String,
    },
    GetState,
    GetSerialNo,
    GetDevPath,
    StartServer,
    Remount {
        force: bool,
    },
    DisableVerity,
    EnableVerity,
    Keygen {
        file: String,
    },
    Bugreport {
        path: Option<String>,
    },
    Usb,
    Reconnect {
        target: Option<String>,
    },
    Attach,
    Detach,
    Sideload {
        file: String,
    },
    Backup {
        args: Vec<String>,
    },
    Restore {
        args: Vec<String>,
    },
    Mdns {
        check: bool,
    },
    Pair {
        args: Vec<String>,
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
const VALUE_OPTIONS: &[&str] = &[
    "--term",
    "--cols",
    "--rows",
    "--timeout",
    "--remove",
    "-e",
    "-z",
    "--compress",
];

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

/// Map `-z <algo>` / `--compress <algo>` onto the compression switch.
///
/// Only LZ4 is implemented: it is the one algorithm AOSP exposes through the same
/// `SyncFlag` bit that a zero-dependency encoder can produce in this codebase.
fn compression_flag(args: &SubArgs) -> crate::error::Result<bool> {
    let Some(v) = args.value(&["-z", "--compress"]) else {
        if args.has(&["-z", "--compress"]) {
            crate::bail!("-z requires an algorithm (only lz4 is available)");
        }
        return Ok(false);
    };
    match v.to_ascii_lowercase().as_str() {
        // `any` lets AOSP pick; LZ4 is the only codec here, so it maps straight onto it.
        "lz4" | "any" => Ok(true),
        other => crate::bail!("unsupported compression '{other}': only lz4 is available"),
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
            // Short options that take a value must consume the next token, otherwise
            // `push -z lz4` would leave `lz4` behind as a positional path.
            if VALUE_OPTIONS.contains(&a.as_str()) {
                let v = rest.get(i + 1).cloned();
                out.options.push((a.clone(), v));
                i += 1;
            } else {
                out.options.push((a.clone(), None));
            }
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

/// Parse flags for install / install-multiple.
fn install_opts(args: &SubArgs) -> command::install::InstallOpts {
    command::install::InstallOpts {
        replace: args.has(&["-r"]),
        downgrade: args.has(&["-d"]),
        grant: args.has(&["-g"]),
        test_only: args.has(&["-t"]),
        sdcard: args.has(&["-s"]),
        forward_lock: args.has(&["-l"]),
        instant: args.has(&["--instant"]),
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
        "devices" | "device" => Commands::Devices {
            long: args.has(&["-l", "--long"]),
        },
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
            pty: args.has(&["-t"]),
            no_pty: args.has(&["-T"]),
            no_stdin: args.has(&["-n"]),
            no_exit_code: args.has(&["-x"]),
            escape: args.value(&["-e"]),
            command: p.clone(),
        },
        "push" => {
            if p.len() < 2 {
                crate::bail!("usage: adb-rs push [--sync] [-z lz4] LOCAL... REMOTE");
            }
            let (locals, rest) = p.split_at(p.len() - 1);
            Commands::Push {
                locals: locals.to_vec(),
                remote: rest[0].clone(),
                sync: args.has(&["--sync"]),
                compress: compression_flag(&args)?,
            }
        }
        "pull" => {
            if p.len() < 2 {
                crate::bail!("usage: adb-rs pull [-a] [-z lz4] REMOTE... LOCAL");
            }
            let (remotes, rest) = p.split_at(p.len() - 1);
            Commands::Pull {
                remotes: remotes.to_vec(),
                local: rest[0].clone(),
                preserve: args.has(&["-a"]),
                compress: compression_flag(&args)?,
            }
        }
        "sync" => Commands::Sync {
            list: args.has(&["-l"]),
            partitions: p.clone(),
        },
        "install" => Commands::Install {
            apk: need(&args, 0, "apk", "install")?,
            opts: install_opts(&args),
        },
        "install-multiple" | "install-multi-package" => Commands::InstallMultiple {
            apks: {
                if p.is_empty() {
                    crate::bail!("install-multiple requires at least one APK");
                }
                p.clone()
            },
            opts: install_opts(&args),
        },
        "uninstall" => Commands::Uninstall {
            keep_data: args.has(&["-k"]),
            package: need(&args, 0, "package", "uninstall")?,
        },
        "get-state" => Commands::GetState,
        "get-serialno" => Commands::GetSerialNo,
        "get-devpath" => Commands::GetDevPath,
        "start-server" => Commands::StartServer,
        "remount" => Commands::Remount {
            force: args.has(&["-R"]),
        },
        "disable-verity" => Commands::DisableVerity,
        "enable-verity" => Commands::EnableVerity,
        "keygen" => Commands::Keygen {
            file: need(&args, 0, "file", "keygen")?,
        },
        "bugreport" => Commands::Bugreport {
            path: p.first().cloned(),
        },
        "usb" => Commands::Usb,
        "reconnect" => Commands::Reconnect {
            target: p.first().cloned(),
        },
        "attach" => Commands::Attach,
        "detach" => Commands::Detach,
        "sideload" => Commands::Sideload {
            file: need(&args, 0, "file", "sideload")?,
        },
        "backup" => Commands::Backup {
            args: rest[1..].to_vec(),
        },
        "restore" => Commands::Restore {
            args: rest[1..].to_vec(),
        },
        "mdns" => match p.first().map(|s| s.as_str()) {
            Some("check") => Commands::Mdns { check: true },
            Some("services") => Commands::Mdns { check: false },
            _ => crate::bail!("usage: adb-rs mdns check|services"),
        },
        "pair" => Commands::Pair { args: p.clone() },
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
        Commands::Keygen { file } => command::extra::keygen(&file)?,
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
                } => command::push::run(
                    &mut client,
                    cli.serial.as_deref(),
                    &locals,
                    &remote,
                    command::push::PushOpts { sync, compress },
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
                    command::extra::sync(&mut client, cli.serial.as_deref(), list, &partitions)?
                }
                Commands::Install { apk, opts } => {
                    command::install::run(&mut client, cli.serial.as_deref(), &apk, opts)?
                }
                Commands::InstallMultiple { apks, opts } => {
                    command::install::run_multiple(&mut client, cli.serial.as_deref(), &apks, opts)?
                }
                Commands::Uninstall { keep_data, package } => command::extra::uninstall(
                    &mut client,
                    cli.serial.as_deref(),
                    keep_data,
                    &package,
                )?,
                Commands::GetState => {
                    command::extra::get_state(&mut client, cli.serial.as_deref())?
                }
                Commands::GetSerialNo => {
                    command::extra::get_serialno(&mut client, cli.serial.as_deref())?
                }
                Commands::GetDevPath => {
                    command::extra::get_devpath(&mut client, cli.serial.as_deref())?
                }
                Commands::StartServer => command::extra::start_server(&mut client)?,
                Commands::Remount { force } => {
                    command::extra::remount(&mut client, cli.serial.as_deref(), force)?
                }
                Commands::DisableVerity => {
                    command::extra::verity(&mut client, cli.serial.as_deref(), true)?
                }
                Commands::EnableVerity => {
                    command::extra::verity(&mut client, cli.serial.as_deref(), false)?
                }
                Commands::Bugreport { path } => {
                    command::extra::bugreport(&mut client, cli.serial.as_deref(), path.as_deref())?
                }
                Commands::Usb => command::extra::usb(&mut client)?,
                Commands::Reconnect { target } => {
                    command::extra::reconnect(&mut client, target.as_deref())?
                }
                Commands::Attach => command::extra::attach(&mut client)?,
                Commands::Detach => command::extra::detach(&mut client)?,
                Commands::Sideload { file } => {
                    command::extra::sideload(&mut client, cli.serial.as_deref(), &file)?
                }
                Commands::Backup { args } => {
                    command::extra::backup(&mut client, cli.serial.as_deref(), &args)?
                }
                Commands::Restore { args } => {
                    command::extra::restore(&mut client, cli.serial.as_deref(), &args)?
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
                            crate::bail!("{}", i18n::tr("wait_kind_unknown", &[other]))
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
                            crate::bail!("{}", i18n::t("usage_reverse"));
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
                            crate::bail!("{}", i18n::t("usage_forward"));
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
        assert!(matches!(c.command, Commands::Devices { .. }));
    }

    #[test]
    fn global_serial_after_subcommand() {
        let c = parse(&["devices", "-s", "X"]).unwrap();
        assert_eq!(c.serial.as_deref(), Some("X"));
    }

    #[test]
    fn shell_passes_flags_through() {
        // Anything after shell must be passed to the device verbatim, not parsed locally.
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
