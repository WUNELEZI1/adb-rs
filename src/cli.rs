//! Hand-written CLI parser: global options, subcommand arguments and the
//! [`Commands`] enum. No clap dependency; output-affecting choices live here.

use crate::command;
use crate::error::Result;
use crate::i18n;

/// Parsed command line (hand-written parser; no clap dependency).
pub(crate) struct Cli {
    pub(crate) serial: Option<String>,
    pub(crate) debug: bool,
    pub(crate) command: Commands,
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
        .ok_or_else(|| crate::anyhow!("{}", i18n::text_args("missing_arg", &[usage, name])))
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

pub(crate) fn parse_cli(raw: &[String]) -> Result<Cli> {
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
