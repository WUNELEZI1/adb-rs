//! End-to-end tests: the real `adb-rs` binary against `scripts/fake-adbd.py`.
//!
//! Every test gets its own fake device (ephemeral TCP port) and its own adb-rs
//! daemon (via `ANDROID_ADB_SERVER_PORT`), so the whole file runs in parallel
//! and never touches a developer's daemon on 5037.
//!
//! The fake device is a Python script because it is also useful by hand:
//!
//! ```text
//! python3 scripts/fake-adbd.py --port 0 --root /tmp/fake-root --verbose
//! ANDROID_ADB_SERVER_PORT=15037 adb-rs connect 127.0.0.1:<printed port>
//! ```
//!
//! If no Python interpreter is available (for example a bare Windows runner)
//! the tests print a short skip note and pass, rather than failing for an
//! environment reason.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT_ID: AtomicU32 = AtomicU32::new(0);

/// Locate a working Python 3 interpreter, if the host has one.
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

fn python_has_lz4(py: &str) -> bool {
    Command::new(py)
        .args(["-c", "import lz4.frame"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Deterministic pseudo-random payload (xorshift32); no external crates.
fn pseudo_random(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        out.push((state & 0xFF) as u8);
    }
    out
}

/// One isolated test environment: a fake device process plus room for a
/// private adb-rs daemon on its own port.
struct Fixture {
    py: String,
    child: Child,
    tmp: PathBuf,
    root: PathBuf,
    log: PathBuf,
    dev_port: u16,
    server_port: u16,
    touched: bool,
}

impl Fixture {
    /// Start a fake device. Returns `None` when Python is unavailable so the
    /// caller can skip instead of failing.
    fn start() -> Option<Fixture> {
        let Some(py) = find_python() else {
            eprintln!("skipping e2e test: no python3 on PATH");
            return None;
        };

        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::temp_dir().join(format!("adb-rs-e2e-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let root = tmp.join("root");
        fs::create_dir_all(&root).expect("create temp root");
        let log = tmp.join("adbd.log");

        let script = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scripts")
            .join("fake-adbd.py");

        let mut child = Command::new(&py)
            .arg(&script)
            .arg("--port")
            .arg("0")
            .arg("--root")
            .arg(&root)
            .arg("--log-file")
            .arg(&log)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn {} {}: {e}", py, script.display()));

        let stdout = child.stdout.take().expect("fake-adbd stdout is piped");
        let mut reader = BufReader::new(stdout);
        let mut banner = String::new();
        reader
            .read_line(&mut banner)
            .expect("read fake-adbd startup line");
        drop(reader);
        let dev_port = banner
            .split("127.0.0.1:")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|port| port.parse::<u16>().ok())
            .unwrap_or_else(|| panic!("unexpected fake-adbd banner: {banner:?}"));

        let server_port = TcpListener::bind(("127.0.0.1", 0))
            .expect("reserve a server port")
            .local_addr()
            .expect("local addr")
            .port();

        Some(Fixture {
            py,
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

    /// Run adb-rs, require success, and return stdout+stderr as text.
    fn ok(&mut self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "adb-rs {args:?} failed ({})\nstdout: {}\nstderr: {}",
            out.status,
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
        assert!(
            out.contains("connected to"),
            "unexpected connect output: {out}"
        );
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

#[test]
fn devices_lists_connected_fake_device() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let out = fx.ok(&["devices"]);
    let serial = fx.serial();
    assert!(
        out.contains(&format!("{serial}\tdevice")),
        "devices output: {out}"
    );
}

#[test]
fn push_pull_small_file_uses_v1() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let data = pseudo_random(4096, 0x1234_5678);
    let local = fx.tmp.join("small.bin");
    fs::write(&local, &data).unwrap();
    let remote = "/data/local/tmp/small.bin";
    let serial = fx.serial();

    let out = fx.ok(&["-s", &serial, "push", local.to_str().unwrap(), remote]);
    assert!(out.contains("pushed"), "push output: {out}");
    assert_eq!(
        fs::read(fx.root().join("data/local/tmp/small.bin")).unwrap(),
        data
    );

    let pulled = fx.tmp.join("small.pulled");
    let out = fx.ok(&["-s", &serial, "pull", remote, pulled.to_str().unwrap()]);
    assert!(out.contains("pulled"), "pull output: {out}");
    assert_eq!(fs::read(&pulled).unwrap(), data);

    let log = fx.adbd_log();
    assert!(
        log.contains("SEND /data/local/tmp/small.bin"),
        "small files should take the v1 path, log:\n{log}"
    );
    assert!(
        log.contains("RECV /data/local/tmp/small.bin"),
        "small pull should take the v1 path, log:\n{log}"
    );
}

#[test]
fn push_pull_large_file_uses_v2() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let data = pseudo_random(300_000, 0xDEAD_BEEF);
    let local = fx.tmp.join("large.bin");
    fs::write(&local, &data).unwrap();
    let remote = "/data/local/tmp/large.bin";
    let serial = fx.serial();

    fx.ok(&["-s", &serial, "push", local.to_str().unwrap(), remote]);
    assert_eq!(
        fs::read(fx.root().join("data/local/tmp/large.bin")).unwrap(),
        data
    );

    let pulled = fx.tmp.join("large.pulled");
    fx.ok(&["-s", &serial, "pull", remote, pulled.to_str().unwrap()]);
    assert_eq!(fs::read(&pulled).unwrap(), data);

    let log = fx.adbd_log();
    assert!(
        log.contains("SND2 /data/local/tmp/large.bin"),
        "large push should use SND2, log:\n{log}"
    );
    assert!(
        log.contains("RCV2 flags=0 path=/data/local/tmp/large.bin"),
        "large pull should use RCV2, log:\n{log}"
    );
}

#[test]
fn push_pull_lz4_roundtrip() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    if !python_has_lz4(&fx.py) {
        eprintln!("skipping lz4 e2e test: python lz4 module not installed");
        return;
    }
    fx.connect();
    // Highly compressible on purpose so the compressed path is obviously taken.
    let data: Vec<u8> = b"ABRACADABRA!".repeat(25_000);
    assert_eq!(data.len(), 300_000);
    let local = fx.tmp.join("rep.bin");
    fs::write(&local, &data).unwrap();
    let remote = "/data/local/tmp/rep.bin";
    let serial = fx.serial();

    let out = fx.ok(&[
        "-s",
        &serial,
        "push",
        "-z",
        "lz4",
        local.to_str().unwrap(),
        remote,
    ]);
    assert!(out.contains("pushed"), "push output: {out}");
    assert_eq!(
        fs::read(fx.root().join("data/local/tmp/rep.bin")).unwrap(),
        data
    );

    let pulled = fx.tmp.join("rep.pulled");
    fx.ok(&[
        "-s",
        &serial,
        "pull",
        "-z",
        "lz4",
        remote,
        pulled.to_str().unwrap(),
    ]);
    assert_eq!(fs::read(&pulled).unwrap(), data);

    let log = fx.adbd_log();
    assert!(
        log.contains("SND2 setup mode=100644 flags=2"),
        "push did not set the LZ4 flag, log:\n{log}"
    );
    assert!(
        log.contains("lz4 frame complete: True"),
        "device side did not see a complete LZ4 frame, log:\n{log}"
    );
    assert!(
        log.contains("RCV2 flags=2 path=/data/local/tmp/rep.bin"),
        "pull did not negotiate LZ4, log:\n{log}"
    );
}

#[test]
fn ls_lists_remote_directory_via_ls_v2() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    let dir = fx.root().join("data/local/tmp/lsdir");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("alpha.txt"), b"aaa").unwrap();
    fs::write(dir.join("beta.bin"), b"bb").unwrap();
    fx.connect();
    let serial = fx.serial();

    let out = fx.ok(&["-s", &serial, "ls", "/data/local/tmp/lsdir"]);
    assert!(out.contains("alpha.txt"), "ls output: {out}");
    assert!(out.contains("beta.bin"), "ls output: {out}");

    let long = fx.ok(&["-s", &serial, "ls", "-l", "/data/local/tmp/lsdir"]);
    assert!(long.contains("alpha.txt"), "ls -l output: {long}");

    let log = fx.adbd_log();
    assert!(
        log.contains("LIS2 /data/local/tmp/lsdir"),
        "ls should use LIS2 when the banner advertises ls_v2, log:\n{log}"
    );
}

#[test]
fn shell_v2_reports_stdout_and_exit_code() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();

    let out = fx.ok(&["-s", &serial, "shell", "echo", "hello"]);
    assert!(out.contains("hello"), "shell output: {out}");

    let exit = fx.run(&["-s", &serial, "shell", "exit", "7"]);
    assert_eq!(exit.status.code(), Some(7), "exit frame not propagated");

    let missing = fx.run(&["-s", &serial, "shell", "nosuchcmd"]);
    assert_eq!(missing.status.code(), Some(127));
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(stderr.contains("not found"), "stderr: {stderr}");

    let ok = fx.run(&["-s", &serial, "shell", "true"]);
    assert!(ok.status.success());
}

#[test]
fn shell_v1_fallback_with_dash_x() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();
    let out = fx.ok(&["-s", &serial, "shell", "-x", "echo", "legacy"]);
    assert!(out.contains("legacy"), "shell -x output: {out}");
}

#[test]
fn pull_missing_remote_file_fails_cleanly() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();
    let dest = fx.tmp.join("missing.out");
    let out = fx.run(&[
        "-s",
        &serial,
        "pull",
        "/data/local/tmp/does-not-exist",
        dest.to_str().unwrap(),
    ]);
    assert!(!out.status.success(), "pull of a missing path must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no such file"),
        "expected the device FAIL message, got: {stderr}"
    );
    assert!(!dest.exists(), "no partial file should be created");
}

#[test]
fn debug_flag_emits_protocol_traces() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.touched = true;
    let stdout_path = fx.tmp.join("debug.out");
    let stderr_path = fx.tmp.join("debug.err");
    let target = fx.serial();
    let status = fx
        .base(&["--debug", "connect", &target])
        .stdout(Stdio::from(fs::File::create(&stdout_path).unwrap()))
        .stderr(Stdio::from(fs::File::create(&stderr_path).unwrap()))
        .status()
        .expect("run --debug connect");
    assert!(status.success(), "--debug connect failed");
    let err = fs::read_to_string(&stderr_path).unwrap();
    assert!(
        err.contains("TRACE"),
        "no TRACE lines in --debug output:\n{err}"
    );
    assert!(err.contains("CNXN"), "handshake not traced:\n{err}");
}

#[test]
fn install_pushes_and_reports_success() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();
    let apk = fx.tmp.join("app.apk");
    fs::write(&apk, pseudo_random(4096, 0xAA55)).unwrap();
    let out = fx.ok(&["-s", &serial, "install", apk.to_str().unwrap()]);
    assert!(out.contains("Success"), "install output: {out}");
    let log = fx.adbd_log();
    assert!(
        log.contains("shell 'pm install "),
        "device did not receive pm install, log:\n{log}"
    );
}

#[test]
fn install_multiple_streams_split_apks() {
    let Some(mut fx) = Fixture::start() else {
        return;
    };
    fx.connect();
    let serial = fx.serial();
    let base = fx.tmp.join("base.apk");
    let split = fx.tmp.join("config.apk");
    fs::write(&base, pseudo_random(300_000, 0xBEEF)).unwrap();
    fs::write(&split, pseudo_random(4096, 0xCAFE)).unwrap();
    let out = fx.ok(&[
        "-s",
        &serial,
        "install-multiple",
        "-r",
        base.to_str().unwrap(),
        split.to_str().unwrap(),
    ]);
    assert!(out.contains("Success"), "install-multiple output: {out}");
    let log = fx.adbd_log();
    assert!(
        log.contains("pm install-write streamed 300000 bytes"),
        "first split not streamed intact, log:\n{log}"
    );
    assert!(
        log.contains("pm install-write streamed 4096 bytes"),
        "second split not streamed intact, log:\n{log}"
    );
}
