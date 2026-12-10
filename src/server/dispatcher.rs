//! Request dispatcher: parses `host:` commands, performs device transport
//! selection, and proxies device-service streams back to the client.

use std::sync::{Arc, Mutex, OnceLock};

use crate::error::{Context, Result};
use crate::rt::Notify;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use crate::device::DeviceManager;
use crate::device::state::ConnectionKind;
use crate::protocol::host::{
    features, parse_target_addr, render_device_list, render_device_list_long,
};
use crate::server::packet::{encode_fail, read_local_message, write_okay_data};
use crate::server::parser::{HostService, WaitForKind, parse_host};
use crate::transport::{DeviceConnection, StreamReader, StreamWriter, TryRead};

/// One registered `forward` entry, owned by the server process.
struct ForwardEntry {
    /// Serial of the device this forward is bound to (`host-serial:<serial>:forward:` form).
    serial: Option<String>,
    local_port: u16,
    remote_spec: String,
    /// Ask the accept thread to exit (sync threads cannot be aborted).
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

/// Process-wide forward registry (the server is a single process, so a static
/// is the natural home — entries survive across client connections, matching
/// how `adb forward` persists until removed or the server exits).
fn forwards() -> &'static Mutex<Vec<ForwardEntry>> {
    static FORWARDS: OnceLock<Mutex<Vec<ForwardEntry>>> = OnceLock::new();
    FORWARDS.get_or_init(|| Mutex::new(Vec::new()))
}

/// Extract the port from a local spec like `tcp:6100`.
fn parse_local_port(spec: &str) -> Option<u16> {
    spec.strip_prefix("tcp:").and_then(|p| p.parse().ok())
}

/// Handle a single client connection for its entire lifetime.
pub fn handle_connection(
    mut stream: TcpStream,
    manager: DeviceManager,
    shutdown: Arc<Notify>,
) -> Result<()> {
    loop {
        let msg = match read_local_message(&mut stream) {
            Ok(m) => m,
            Err(_) => break, // client disconnected
        };
        let service = String::from_utf8_lossy(&msg).to_string();
        debug!("host command: {service}");

        let host = match parse_host(&service) {
            Some(h) => h,
            None => {
                stream.write_all(&encode_fail("unknown command"))?;
                continue;
            }
        };

        match host {
            HostService::Version => {
                // ADB protocol version (decimal 42 -> "002a").
                write_okay_data(&mut stream, b"002a")?;
            }
            HostService::Devices => {
                let list = render_device_list(&manager);
                write_okay_data(&mut stream, list.as_bytes())?;
            }
            HostService::DevicesLong => {
                let list = render_device_list_long(&manager);
                write_okay_data(&mut stream, list.as_bytes())?;
            }
            HostService::TrackDevices => {
                // Emit an initial OKAY (no payload); thereafter re-emit the
                // device list on every change to the managed set until the
                // client disconnects or the server shuts down.
                stream.write_all(b"OKAY")?;
                stream.flush()?;
                let mut last = render_device_list(&manager);
                stream.write_all(last.as_bytes())?;
                stream.flush()?;
                // Sync version: compare the device list every 150 ms instead of Notify wakeups.
                loop {
                    if shutdown.is_set() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    let now = render_device_list(&manager);
                    if now != last {
                        stream.write_all(now.as_bytes())?;
                        stream.flush()?;
                        last = now;
                    }
                }
                break;
            }
            HostService::Features => {
                write_okay_data(&mut stream, features().as_bytes())?;
            }
            HostService::Connect(target) => {
                handle_connect(&mut stream, &manager, &target)?;
            }
            HostService::Disconnect(target) => {
                handle_disconnect(&mut stream, &manager, &target)?;
            }
            HostService::Kill => {
                write_okay_data(&mut stream, b"OK")?;
                // Wake every waiter (listener loop *and* the top-level task that
                // owns the process) so the whole server terminates.
                shutdown.notify_waiters();
                break;
            }
            HostService::Transport(serial) => {
                let conn = match manager.get(&serial) {
                    Some(c) => c,
                    None => {
                        stream.write_all(&encode_fail("device not found"))?;
                        continue;
                    }
                };
                stream.write_all(b"OKAY")?;
                let svc = read_local_message(&mut stream)?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str)?;
                break;
            }
            HostService::SerialService { serial, service } => {
                // `host-serial:<serial>:forward:<spec>` is still a host service:
                // this server must create the listener instead of proxying it as a device service.
                if let Some(spec) = service.strip_prefix("forward:") {
                    if let Err(e) = handle_forward(&mut stream, &manager, spec, Some(&serial)) {
                        stream.write_all(&encode_fail(&format!("{e:#}")))?;
                    }
                    break;
                }
                let conn = match manager.get(&serial) {
                    Some(c) => c,
                    None => {
                        stream.write_all(&encode_fail("device not found"))?;
                        continue;
                    }
                };
                stream.write_all(b"OKAY")?;
                proxy_device(stream, &conn, &service)?;
                break;
            }
            HostService::TransportUsb => {
                let serial = match first_device(&manager, ConnectionKind::Usb) {
                    Some(s) => s,
                    None => {
                        stream.write_all(&encode_fail("no usb device"))?;
                        continue;
                    }
                };
                let conn = manager.get(&serial).unwrap();
                stream.write_all(b"OKAY")?;
                let svc = read_local_message(&mut stream)?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str)?;
                break;
            }
            HostService::TransportLocal => {
                let serial = match first_device(&manager, ConnectionKind::Tcp) {
                    Some(s) => s,
                    None => {
                        stream.write_all(&encode_fail("no tcp device"))?;
                        continue;
                    }
                };
                let conn = manager.get(&serial).unwrap();
                stream.write_all(b"OKAY")?;
                let svc = read_local_message(&mut stream)?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str)?;
                break;
            }
            HostService::Forward(spec) => {
                if let Err(e) = handle_forward(&mut stream, &manager, &spec, None) {
                    stream.write_all(&encode_fail(&format!("{e:#}")))?;
                }
            }
            HostService::ListForward => {
                let mut out = String::new();
                for e in forwards().lock().unwrap().iter() {
                    let serial = e.serial.as_deref().unwrap_or("any");
                    out.push_str(&format!(
                        "{} tcp:{} {}\n",
                        serial, e.local_port, e.remote_spec
                    ));
                }
                write_okay_data(&mut stream, out.as_bytes())?;
            }
            HostService::ForwardRemove(local) => {
                // Official adb returns FAIL for a missing forward ("listener '<spec>' not found",
                // exit code 1); it is not idempotent.
                let port = parse_local_port(&local);
                let removed = port.and_then(|port| {
                    let mut fwd = forwards().lock().unwrap();
                    fwd.iter()
                        .position(|e| e.local_port == port)
                        .map(|pos| fwd.remove(pos))
                });
                match removed {
                    Some(e) => {
                        stop_forward(e);
                        write_okay_data(&mut stream, b"OK")?;
                    }
                    None => {
                        stream.write_all(&encode_fail(&format!("listener '{local}' not found")))?
                    }
                }
            }
            HostService::ForwardRemoveAll => {
                for e in forwards().lock().unwrap().drain(..) {
                    stop_forward(e);
                }
                write_okay_data(&mut stream, b"OK")?;
            }
            HostService::GetState(serial) => {
                let state = manager.get(&serial).map(|_| "device").unwrap_or("offline");
                write_okay_data(&mut stream, state.as_bytes())?;
            }
            HostService::DeviceFeatures(serial) => {
                let feats = manager
                    .get(&serial)
                    .map(|c| c.info().features.join(","))
                    .unwrap_or_default();
                write_okay_data(&mut stream, feats.as_bytes())?;
            }
            HostService::GetDevPath(_) => {
                // USB devices are WinUSB nodes on Windows and have no Linux-style
                // `usb:bus-port` path; TCP devices never had one.
                write_okay_data(&mut stream, b"unknown")?;
            }
            HostService::Usb => {
                // Ask the device's adbd to switch back to USB mode. On TCP devices this drops the current
                // transport, matching official `adb usb`.
                match first_device_any(&manager) {
                    Some(serial) => {
                        if let Some(conn) = manager.get(&serial) {
                            let _ = conn.open_stream("usb:").map(|mut s| {
                                // consume adbd's notice and return immediately (the connection drops right after)
                                let _ = s.read();
                            });
                        }
                        write_okay_data(&mut stream, b"restarting in USB mode")?;
                    }
                    None => stream.write_all(&encode_fail("no devices/emulators found"))?,
                }
            }
            HostService::Reconnect(target) => {
                // Dropping the transport is enough; client/device reconnect automatically (TCP needs a new connect).
                let drop_all = target.is_empty() || target == "host" || target == "device";
                if drop_all {
                    for d in manager.list() {
                        if d.kind == ConnectionKind::Tcp {
                            manager.remove(&d.serial);
                        }
                    }
                }
                write_okay_data(&mut stream, b"reconnecting")?;
            }
            HostService::Detach => {
                let mut n = 0;
                for d in manager.list() {
                    if d.kind == ConnectionKind::Usb {
                        manager.remove(&d.serial);
                        n += 1;
                    }
                }
                write_okay_data(&mut stream, format!("detached {n} device(s)").as_bytes())?;
            }
            HostService::Attach => {
                let _ = manager.refresh_usb();
                write_okay_data(&mut stream, b"attached")?;
            }
            HostService::WaitFor(kind) => {
                // Server-side `host:wait-for-*`: block until a matching online
                // device appears (or the server shuts down), then OKAY. The
                // client-side `wait-for-device` command polls `host:devices`
                // instead; this branch serves clients that use the host
                // service form directly.
                let conn_kind = match kind {
                    WaitForKind::Any => None,
                    WaitForKind::Usb => Some(ConnectionKind::Usb),
                    WaitForKind::Local => Some(ConnectionKind::Tcp),
                };
                loop {
                    if manager.first_matching(conn_kind).is_some() {
                        stream.write_all(b"OKAY")?;
                        stream.flush()?;
                        break;
                    }
                    if shutdown.is_set() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                break;
            }
            HostService::Probe => {
                // Identity probe: report that this is adb-rs so the client can
                // reject a foreign adb daemon occupying port 5037.
                write_okay_data(&mut stream, b"adb-rs")?;
            }
        }
    }
    Ok(())
}

fn handle_connect(stream: &mut TcpStream, manager: &DeviceManager, target: &str) -> Result<()> {
    // Parse failures must answer FAIL: a bare `?` closes the connection, the client only sees EOF
    // and reports a misleading "failed to fill whole buffer".
    let addr = match parse_target_addr(target) {
        Ok(a) => a,
        Err(e) => {
            stream.write_all(&encode_fail(&format!(
                "failed to resolve host: '{target}': {e}"
            )))?;
            return Ok(());
        }
    };
    match manager.connect_tcp(addr) {
        Ok(()) => {
            let msg = format!("connected to {target}\n");
            write_okay_data(stream, msg.as_bytes())?;
        }
        Err(e) => {
            stream.write_all(&encode_fail(&format!("failed to connect: {e}")))?;
        }
    }
    Ok(())
}

fn handle_disconnect(stream: &mut TcpStream, manager: &DeviceManager, target: &str) -> Result<()> {
    if target.is_empty() {
        for d in manager.list() {
            if d.kind == ConnectionKind::Tcp {
                manager.remove(&d.serial);
            }
        }
        write_okay_data(stream, b"disconnected everything\n")?;
    } else {
        let addr = parse_target_addr(target).context("invalid disconnect target")?;
        let serial = format!("{}:{}", addr.ip(), addr.port());
        manager.remove(&serial);
        let msg = format!("disconnected {target}\n");
        write_okay_data(stream, msg.as_bytes())?;
    }
    Ok(())
}

fn handle_forward(
    stream: &mut TcpStream,
    manager: &DeviceManager,
    spec: &str,
    serial: Option<&str>,
) -> Result<()> {
    // `norebind:` forbids replacing an existing forward on the same local
    // port; a plain forward replaces it — matching AOSP `handle_forward_request`.
    let norebind = spec.strip_prefix("norebind:").is_some();
    let spec = spec.strip_prefix("norebind:").unwrap_or(spec);
    let (local, remote) = spec
        .split_once(';')
        .context("invalid forward spec (expected local;remote)")?;
    let local_port: u16 = local
        .strip_prefix("tcp:")
        .context("only tcp local forward is supported")?
        .parse()
        .context("invalid local port")?;

    // Official adb validates the remote port when creating the forward; port 0 must be rejected up front.
    if let Some(remote_port) = remote.strip_prefix("tcp:") {
        match remote_port.parse::<u16>() {
            Ok(0) => {
                stream.write_all(&encode_fail("Invalid destination port: '0'"))?;
                return Ok(());
            }
            Err(_) => {
                stream.write_all(&encode_fail(&format!(
                    "Invalid destination port: '{remote_port}'"
                )))?;
                return Ok(());
            }
            Ok(_) => {}
        }
    }

    // Rebind semantics (before binding, so the old listener is released first):
    //   * existing forward + norebind  -> FAIL
    //   * existing forward + plain     -> abort the old listener, then rebind
    // The mutex is never held across an await point (MutexGuard is !Send).
    enum Rebind {
        None,
        Handle(
            std::sync::Arc<std::sync::atomic::AtomicBool>,
            std::thread::JoinHandle<()>,
        ),
        Conflict,
    }
    let action = {
        let mut fwd = forwards().lock().unwrap();
        match fwd.iter().position(|e| e.local_port == local_port) {
            Some(_) if norebind => Rebind::Conflict,
            Some(pos) => {
                let e = fwd.remove(pos);
                Rebind::Handle(e.stop, e.handle)
            }
            None => Rebind::None,
        }
    };
    // When rebinding an existing port, official adb returns no port (empty payload).
    let rebound = matches!(&action, Rebind::Handle(..));
    match action {
        Rebind::Conflict => {
            stream.write_all(&encode_fail(&format!(
                "cannot rebind: tcp:{local_port} is already forwarded"
            )))?;
            return Ok(());
        }
        // Await the old task's exit: abort() only schedules cancellation; the
        // listener (and its port) is released when the task's future is
        // dropped, which JoinHandle::await guarantees.
        Rebind::Handle(stop, handle) => {
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = handle.join();
        }
        Rebind::None => {}
    }

    let listener = match TcpListener::bind(("127.0.0.1", local_port)) {
        Ok(l) => l,
        Err(e) => {
            stream.write_all(&encode_fail(&format!("cannot bind tcp:{local_port}: {e}")))?;
            return Ok(());
        }
    };
    let manager = manager.clone();
    let remote = remote.to_string();
    let fmt_remote = remote.clone();
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_thread = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        loop {
            if stop_thread.load(std::sync::atomic::Ordering::Relaxed) {
                break;
            }
            match listener.accept() {
                Ok((client, _)) => {
                    let _ = client.set_nonblocking(false);
                    let m = manager.clone();
                    let rspec = remote.clone();
                    std::thread::spawn(move || {
                        if let Err(e) = forward_connection(client, &m, &rspec) {
                            warn!("forward connection error: {e:#}");
                        }
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(_) => break,
            }
        }
    });

    forwards().lock().unwrap().push(ForwardEntry {
        serial: serial.map(|s| s.to_string()),
        local_port,
        remote_spec: fmt_remote.clone(),
        stop,
        handle,
    });

    let msg = if rebound {
        String::new()
    } else {
        format!("{local_port}\n")
    };
    write_okay_data(stream, msg.as_bytes())?;
    Ok(())
}

/// Tell the forward thread to exit and wait until it releases the port.
fn stop_forward(e: ForwardEntry) {
    e.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = e.handle.join();
}

fn forward_connection(client: TcpStream, manager: &DeviceManager, remote_spec: &str) -> Result<()> {
    let serial = first_device_any(manager).context("no device available for forward")?;
    let conn = manager.get(&serial).context("device vanished")?;
    let (writer, reader) = conn.open_stream(remote_spec)?.split();
    proxy_stream(client, writer, reader)
}

/// Proxy a single device-service stream: bridge client socket <-> device.
fn proxy_device(stream: TcpStream, conn: &DeviceConnection, service: &str) -> Result<()> {
    let (writer, reader) = conn.open_stream(service)?.split();
    proxy_stream(stream, writer, reader)
}

fn proxy_stream(stream: TcpStream, writer: StreamWriter, mut reader: StreamReader) -> Result<()> {
    let mut cw = stream;
    let mut cr = cw.try_clone()?;
    let w = writer.clone();
    let t1 = std::thread::spawn(move || {
        let mut buf = [0u8; 65536];
        loop {
            match cr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
        w.close();
    });
    let t2 = std::thread::spawn(move || {
        // Batched write: each device WRTE frame is ~64 KiB, and per-chunk write_all causes thousands of
        // syscalls. After the first chunk, drain cached chunks from the channel and merge them into one
        // large write (capped at 1 MiB to avoid unbounded latency). It is a transparent byte stream
        // for upper layers; FIN semantics stay identical after the loop.
        const BATCH_LIMIT: usize = 1024 * 1024;
        let mut batch: Vec<u8> = Vec::with_capacity(BATCH_LIMIT);
        let mut pending = reader.read();
        while let Some(first) = pending {
            batch.clear();
            batch.extend_from_slice(&first);
            let mut ended = false;
            while batch.len() < BATCH_LIMIT {
                match reader.try_read() {
                    TryRead::Data(chunk) => batch.extend_from_slice(&chunk),
                    TryRead::WouldBlock => break,
                    TryRead::End => {
                        ended = true;
                        break;
                    }
                }
            }
            debug!("proxy device->client {} bytes (batch)", batch.len());
            if cw.write_all(&batch).is_err() {
                break;
            }
            // End-of-stream was seen while batching: write it out and exit without blocking again.
            if ended {
                break;
            }
            pending = reader.read();
        }
        // Device stream ended -> send FIN to the client. Dropping alone is not enough: t1 still holds
        // a clone of the socket, so no FIN is sent and the client blocks forever (hanging shell/pull).
        let _ = cw.shutdown(std::net::Shutdown::Write);
        debug!("proxy device->client stream ended");
    });
    let _ = t1.join();
    let _ = t2.join();
    Ok(())
}

fn first_device(manager: &DeviceManager, kind: ConnectionKind) -> Option<String> {
    manager
        .list()
        .into_iter()
        .find(|d| d.kind == kind)
        .map(|d| d.serial)
}

fn first_device_any(manager: &DeviceManager) -> Option<String> {
    manager.list().into_iter().next().map(|d| d.serial)
}
