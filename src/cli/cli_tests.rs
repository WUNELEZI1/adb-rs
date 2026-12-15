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
