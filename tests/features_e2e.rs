//! E2E coverage for the batch-1/batch-2 features: dry-run push, symlink push,
//! server-status, track-app, track-devices protobuf and streamed APEX install.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

fn find_python() -> Option<String> {
    for candidate in ["python3", "python"] {
        if let Ok(out) = Command::new(candidate)
            .args(["-c", "print('ok')"])
            .stdin(Stdio::null())
            .output()
            && out.status.success()
            && String::from_utf8_lossy(&out.stdout).trim() == "ok"
        {
            return Some(candidate.to_string());
        }
    }
    None
}

struct Fixture {
    child: Child,
    tmp: PathBuf,
    root: PathBuf,
    log: PathBuf,
    dev_port: u16,
    server_port: u16,
    touched: bool,
}

impl Fixture {
    fn start() -> Option<Fixture> {
        Self::start_with_features(None)
    }

    fn start_with_features(features: Option<&str>) -> Option<Fixture> {
        let Some(py) = find_python() else {
            eprintln!("skipping e2e test: no python3 on PATH");
            return None;
        };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!("adb-rs-feat-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("root");
        fs::create_dir_all(&root).expect("create temp root");
        let log = tmp.join("adbd.log");
        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scripts")
            .join("fake-adbd.py");
        let mut cmd = Command::new(&py);
        cmd.arg(&script)
            .args(["--port", "0", "--root"])
            .arg(&root)
            .arg("--log-file")
            .arg(&log)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(f) = features {
            cmd.arg("--features").arg(f);
        }
        let mut child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {} {}: {e}", py, script.display()));
        let stdout = child.stdout.take().expect("fake-adbd stdout is piped");
        let mut reader = BufReader::new(stdout);
        let mut banner = String::new();
        reader.read_line(&mut banner).expect("read startup line");
        let dev_port = banner
            .split("127.0.0.1:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("unexpected fake-adbd banner: {banner:?}"));
        let server_port = TcpListener::bind(("127.0.0.1", 0))
            .expect("reserve server port")
            .local_addr()
            .expect("local addr")
            .port();
        Some(Fixture {
            child,
            tmp,
            root,
            log,
            dev_port,
            server_port,
            touched: false,
        })
    }

    fn binary() -> &'static str {
        env!("CARGO_BIN_EXE_adb-rs")
    }

    fn base(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(Self::binary());
        cmd.args(args)
            .env("ANDROID_ADB_SERVER_PORT", self.server_port.to_string())
            .stdin(Stdio::null());
        cmd
    }

    fn run(&mut self, args: &[&str]) -> Output {
        self.touched = true;
        self.base(args).output().expect("run adb-rs")
    }

    fn ok(&mut self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "adb-rs {args:?} failed\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    fn serial(&self) -> String {
        format!("127.0.0.1:{}", self.dev_port)
    }

    fn connect(&mut self) {
        let target = self.serial();
        let out = self.ok(&["connect", &target]);
        assert!(out.contains("connected to"), "connect output: {out}");
    }

    fn adbd_log(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }

    fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if self.touched {
            let _ = Command::new(Self::binary())
                .arg("kill-server")
                .env("ANDROID_ADB_SERVER_PORT", self.server_port.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.tmp);
    }
}

fn encode_local(payload: &[u8]) -> Vec<u8> {
    let mut v = format!("{:04x}", payload.len()).into_bytes();
    v.extend_from_slice(payload);
    v
}

fn read_local(stream: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let mut head = [0u8; 4];
    stream.read_exact(&mut head)?;
    let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap(), 16)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let mut payload = vec![0u8; len];
    stream.read_exact(&mut payload)?;
    Ok(payload)
}

fn host_request(port: u16, service: &str) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.write_all(&encode_local(service.as_bytes())).unwrap();
    let mut status = [0u8; 4];
    s.read_exact(&mut status).unwrap();
    assert_eq!(&status, b"OKAY");
    read_local(&mut s).unwrap()
}

#[test]
fn server_status_and_host_features_report_new_capabilities() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let out = fx.ok(&["server-status"]);
    assert!(out.contains("usb_backend: NATIVE"), "status: {out}");
    assert!(out.contains("mdns_backend: OPENSCREEN"), "status: {out}");
    assert!(out.contains("version: "), "status: {out}");
    assert!(out.contains("burst_mode: false"), "status: {out}");

    let feats = String::from_utf8(host_request(fx.server_port, "host:host-features")).unwrap();
    for f in [
        "push_sync",
        "sendrecv_v2_dry_run_send",
        "fixed_push_symlink_timestamp",
        "server_status",
        "track_app",
        "devicetracker_proto_format",
        "app_info",
        "apex",
    ] {
        assert!(feats.split(',').any(|x| x == f), "missing {f} in {feats}");
    }
}

#[test]
fn push_dry_run_transfers_without_storing() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let local = fx.tmp.join("dry.bin");
    fs::write(&local, b"dry run payload").unwrap();
    let serial = fx.serial();
    let out = fx.ok(&[
        "-s",
        &serial,
        "push",
        "-n",
        local.to_str().unwrap(),
        "/data/local/tmp/dry.bin",
    ]);
    assert!(out.contains("pushed"), "push output: {out}");
    assert!(
        !fx.root().join("data/local/tmp/dry.bin").exists(),
        "dry run must not create the remote file"
    );
    let log = fx.adbd_log();
    assert!(
        log.contains("SND2 setup mode=100644 flags=2147483648"),
        "dry-run flag missing, log:\n{log}"
    );
    assert!(log.contains("dry_run=True"), "log:\n{log}");
}

#[test]
fn push_dry_run_rejected_without_device_feature() {
    let Some(mut fx) = Fixture::start_with_features(Some("shell_v2,stat_v2,ls_v2,sendrecv_v2"))
    else {
        return;
    };
    fx.connect();
    let local = fx.tmp.join("dry.bin");
    fs::write(&local, b"payload").unwrap();
    let serial = fx.serial();
    let out = fx.run(&[
        "-s",
        &serial,
        "push",
        "-n",
        local.to_str().unwrap(),
        "/data/local/tmp/dry.bin",
    ]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("dry-run not supported by the device"),
        "stderr: {err}"
    );
}

#[cfg(unix)]
#[test]
fn push_symlink_creates_link_with_timestamp() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let local = fx.tmp.join("thelink");
    std::os::unix::fs::symlink("target-name", &local).unwrap();
    let serial = fx.serial();
    let out = fx.ok(&[
        "-s",
        &serial,
        "push",
        local.to_str().unwrap(),
        "/data/local/tmp/thelink",
    ]);
    assert!(out.contains("pushed"), "push output: {out}");
    let remote = fx.root().join("data/local/tmp/thelink");
    let meta = fs::symlink_metadata(&remote).expect("remote symlink metadata");
    assert!(meta.file_type().is_symlink(), "remote is not a symlink");
    assert_eq!(fs::read_link(&remote).unwrap(), Path::new("target-name"));
    let local_mtime = fs::symlink_metadata(&local)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let remote_mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(local_mtime, remote_mtime, "symlink mtime was not preserved");
    assert!(
        fx.adbd_log().contains("mode=120777"),
        "log:\n{}",
        fx.adbd_log()
    );
}

#[test]
fn track_app_decodes_text_and_binary_frames() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();
    let text = fx.ok(&["-s", &serial, "track-app"]);
    assert!(text.contains("Process count: 1"), "text output: {text}");
    assert!(text.contains("pid: 1234"), "text output: {text}");
    assert!(
        text.contains("process_name: \"com.example\""),
        "text output: {text}"
    );
    assert!(
        text.contains("package_names: \"com.example.extra\""),
        "text output: {text}"
    );
    let out = fx.run(&["-s", &serial, "track-app", "--proto-binary"]);
    assert!(out.status.success());
    assert!(out.stdout.len() > 8);
    assert!(
        out.stdout[4..]
            .windows(b"com.example".len())
            .any(|w| w == b"com.example"),
        "binary frame lacks protobuf payload"
    );
}

#[test]
fn track_devices_proto_stream_has_framed_devices_message() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let mut s = TcpStream::connect(("127.0.0.1", fx.server_port)).unwrap();
    s.write_all(&encode_local(b"host:track-devices-proto-text"))
        .unwrap();
    let mut status = [0u8; 4];
    s.read_exact(&mut status).unwrap();
    assert_eq!(&status, b"OKAY");
    let frame = read_local(&mut s).unwrap();
    let text = String::from_utf8_lossy(&frame);
    assert!(text.contains("serial: \"127.0.0.1:"), "frame: {text}");
    assert!(text.contains("state: DEVICE"), "frame: {text}");
    assert!(text.contains("connection_type: SOCKET"), "frame: {text}");

    let mut s = TcpStream::connect(("127.0.0.1", fx.server_port)).unwrap();
    s.write_all(&encode_local(b"host:track-devices-proto-binary"))
        .unwrap();
    s.read_exact(&mut status).unwrap();
    assert_eq!(&status, b"OKAY");
    let bin = read_local(&mut s).unwrap();
    assert!(
        bin.windows(b"127.0.0.1:".len()).any(|w| w == b"127.0.0.1:"),
        "binary proto should contain the serial"
    );
}

#[test]
fn apex_install_streams_to_package_manager() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let apex = fx.tmp.join("sample.apex");
    let payload = vec![b'Z'; 200_000];
    fs::write(&apex, &payload).unwrap();
    let serial = fx.serial();
    let out = fx.ok(&["-s", &serial, "install", apex.to_str().unwrap()]);
    assert!(out.contains("Success"), "install output: {out}");
    let log = fx.adbd_log();
    assert!(
        log.contains("streamed install 200000 bytes: cmd package install -S 200000 --apex"),
        "log:\n{log}"
    );
    assert!(
        !log.contains("sample.apex"),
        "APEX must not be pushed to /data/local/tmp:\n{log}"
    );
}
