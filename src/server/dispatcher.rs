//! Request dispatcher: parses `host:` commands, performs device transport
//! selection, and proxies device-service streams back to the client.

use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tracing::{debug, warn};

use crate::device::state::ConnectionKind;
use crate::device::DeviceManager;
use crate::protocol::host::{features, parse_target_addr, render_device_list, render_device_list_long};
use crate::server::packet::{encode_fail, read_local_message, write_okay_data};
use crate::server::parser::{parse_host, WaitForKind, HostService};
use crate::transport::{DeviceConnection, StreamReader, StreamWriter};

/// One registered `forward` entry, owned by the server process.
struct ForwardEntry {
    local_port: u16,
    remote_spec: String,
    /// The accept-loop task; aborting it drops the listener.
    handle: tokio::task::JoinHandle<()>,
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
pub async fn handle_connection(
    mut stream: TcpStream,
    manager: DeviceManager,
    shutdown: Arc<Notify>,
) -> Result<()> {
    loop {
        let msg = match read_local_message(&mut stream).await {
            Ok(m) => m,
            Err(_) => break, // client disconnected
        };
        let service = String::from_utf8_lossy(&msg).to_string();
        debug!("host command: {service}");

        let host = match parse_host(&service) {
            Some(h) => h,
            None => {
                stream.write_all(&encode_fail("unknown command")).await?;
                continue;
            }
        };

        match host {
            HostService::Version => {
                // ADB protocol version (decimal 42 -> "002a").
                write_okay_data(&mut stream, b"002a").await?;
            }
            HostService::Devices => {
                let list = render_device_list(&manager).await;
                write_okay_data(&mut stream, list.as_bytes()).await?;
            }
            HostService::DevicesLong => {
                let list = render_device_list_long(&manager).await;
                write_okay_data(&mut stream, list.as_bytes()).await?;
            }
            HostService::TrackDevices => {
                // Emit an initial OKAY (no payload); thereafter re-emit the
                // device list on every change to the managed set until the
                // client disconnects or the server shuts down.
                stream.write_all(b"OKAY").await?;
                stream.flush().await?;
                let changed = manager.changed();
                loop {
                    let list = render_device_list(&manager).await;
                    stream.write_all(list.as_bytes()).await?;
                    stream.flush().await?;
                    tokio::select! {
                        _ = shutdown.notified() => break,
                        _ = changed.notified() => {}
                    }
                }
                break;
            }
            HostService::Features => {
                write_okay_data(&mut stream, features().as_bytes()).await?;
            }
            HostService::Connect(target) => {
                handle_connect(&mut stream, &manager, &target).await?;
            }
            HostService::Disconnect(target) => {
                handle_disconnect(&mut stream, &manager, &target).await?;
            }
            HostService::Kill => {
                write_okay_data(&mut stream, b"OK").await?;
                // Wake every waiter (listener loop *and* the top-level task that
                // owns the process) so the whole server terminates.
                shutdown.notify_waiters();
                break;
            }
            HostService::Transport(serial) => {
                let conn = match manager.get(&serial).await {
                    Some(c) => c,
                    None => {
                        stream.write_all(&encode_fail("device not found")).await?;
                        continue;
                    }
                };
                stream.write_all(b"OKAY").await?;
                let svc = read_local_message(&mut stream).await?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str).await?;
                break;
            }
            HostService::SerialService { serial, service } => {
                let conn = match manager.get(&serial).await {
                    Some(c) => c,
                    None => {
                        stream.write_all(&encode_fail("device not found")).await?;
                        continue;
                    }
                };
                stream.write_all(b"OKAY").await?;
                proxy_device(stream, &conn, &service).await?;
                break;
            }
            HostService::TransportUsb => {
                let serial = match first_device(&manager, ConnectionKind::Usb).await {
                    Some(s) => s,
                    None => {
                        stream.write_all(&encode_fail("no usb device")).await?;
                        continue;
                    }
                };
                let conn = manager.get(&serial).await.unwrap();
                stream.write_all(b"OKAY").await?;
                let svc = read_local_message(&mut stream).await?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str).await?;
                break;
            }
            HostService::TransportLocal => {
                let serial = match first_device(&manager, ConnectionKind::Tcp).await {
                    Some(s) => s,
                    None => {
                        stream.write_all(&encode_fail("no tcp device")).await?;
                        continue;
                    }
                };
                let conn = manager.get(&serial).await.unwrap();
                stream.write_all(b"OKAY").await?;
                let svc = read_local_message(&mut stream).await?;
                let svc_str = String::from_utf8_lossy(&svc).to_string();
                proxy_device(stream, &conn, &svc_str).await?;
                break;
            }
            HostService::Forward(spec) => {
                handle_forward(&mut stream, &manager, &spec).await?;
            }
            HostService::ListForward => {
                let mut out = String::new();
                for e in forwards().lock().unwrap().iter() {
                    out.push_str(&format!(
                        "any\ttcp:{}\t{}\n",
                        e.local_port, e.remote_spec
                    ));
                }
                write_okay_data(&mut stream, out.as_bytes()).await?;
            }
            HostService::ForwardRemove(local) => {
                // Idempotent remove: OKAY even if nothing matched, like adb.
                if let Some(port) = parse_local_port(&local) {
                    let mut fwd = forwards().lock().unwrap();
                    if let Some(pos) = fwd.iter().position(|e| e.local_port == port) {
                        let e = fwd.remove(pos);
                        e.handle.abort();
                    }
                }
                write_okay_data(&mut stream, b"OK").await?;
            }
            HostService::ForwardRemoveAll => {
                for e in forwards().lock().unwrap().drain(..) {
                    e.handle.abort();
                }
                write_okay_data(&mut stream, b"OK").await?;
            }
            HostService::GetState(serial) => {
                let state = manager
                    .get(&serial)
                    .await
                    .map(|_| "device")
                    .unwrap_or("offline");
                write_okay_data(&mut stream, state.as_bytes()).await?;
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
                let changed = manager.changed();
                loop {
                    if manager.first_matching(conn_kind).await.is_some() {
                        stream.write_all(b"OKAY").await?;
                        stream.flush().await?;
                        break;
                    }
                    tokio::select! {
                        _ = shutdown.notified() => break,
                        _ = changed.notified() => {}
                    }
                }
                break;
            }
            HostService::Probe => {
                // Identity probe: report that this is adb-rs so the client can
                // reject a foreign adb daemon occupying port 5037.
                write_okay_data(&mut stream, b"adb-rs").await?;
            }
        }
    }
    Ok(())
}

async fn handle_connect(
    stream: &mut TcpStream,
    manager: &DeviceManager,
    target: &str,
) -> Result<()> {
    let addr = parse_target_addr(target).context("invalid connect target")?;
    match manager.connect_tcp(addr).await {
        Ok(()) => {
            let msg = format!("connected to {target}\n");
            write_okay_data(stream, msg.as_bytes()).await?;
        }
        Err(e) => {
            stream.write_all(&encode_fail(&format!("failed to connect: {e}"))).await?;
        }
    }
    Ok(())
}

async fn handle_disconnect(
    stream: &mut TcpStream,
    manager: &DeviceManager,
    target: &str,
) -> Result<()> {
    if target.is_empty() {
        for d in manager.list().await {
            if d.kind == ConnectionKind::Tcp {
                manager.remove(&d.serial).await;
            }
        }
        write_okay_data(stream, b"disconnected everything\n").await?;
    } else {
        let addr = parse_target_addr(target).context("invalid disconnect target")?;
        let serial = format!("{}:{}", addr.ip(), addr.port());
        manager.remove(&serial).await;
        let msg = format!("disconnected {target}\n");
        write_okay_data(stream, msg.as_bytes()).await?;
    }
    Ok(())
}

async fn handle_forward(
    stream: &mut TcpStream,
    manager: &DeviceManager,
    spec: &str,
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

    // Rebind semantics (before binding, so the old listener is released first):
    //   * existing forward + norebind  -> FAIL
    //   * existing forward + plain     -> abort the old listener, then rebind
    // The mutex is never held across an await point (MutexGuard is !Send).
    enum Rebind {
        None,
        Rebind(tokio::task::JoinHandle<()>),
        Conflict,
    }
    let action = {
        let mut fwd = forwards().lock().unwrap();
        match fwd.iter().position(|e| e.local_port == local_port) {
            Some(_) if norebind => Rebind::Conflict,
            Some(pos) => Rebind::Rebind(fwd.remove(pos).handle),
            None => Rebind::None,
        }
    };
    match action {
        Rebind::Conflict => {
            stream
                .write_all(&encode_fail(&format!(
                    "cannot rebind: tcp:{local_port} is already forwarded"
                )))
                .await?;
            return Ok(());
        }
        // Await the old task's exit: abort() only schedules cancellation; the
        // listener (and its port) is released when the task's future is
        // dropped, which JoinHandle::await guarantees.
        Rebind::Rebind(handle) => {
            handle.abort();
            let _ = handle.await;
        }
        Rebind::None => {}
    }

    let listener = match TcpListener::bind(("127.0.0.1", local_port)).await {
        Ok(l) => l,
        Err(e) => {
            stream
                .write_all(&encode_fail(&format!(
                    "cannot bind tcp:{local_port}: {e}"
                )))
                .await?;
            return Ok(());
        }
    };
    let manager = manager.clone();
    let remote = remote.to_string();
    let fmt_remote = remote.clone();
    let handle = tokio::spawn(async move {
        loop {
            let (client, _) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => break,
            };
            let m = manager.clone();
            let rspec = remote.clone();
            tokio::spawn(async move {
                if let Err(e) = forward_connection(client, &m, &rspec).await {
                    warn!("forward connection error: {e:#}");
                }
            });
        }
    });

    forwards().lock().unwrap().push(ForwardEntry {
        local_port,
        remote_spec: fmt_remote.clone(),
        handle,
    });

    let msg = format!("0\tforward tcp:{local_port} ; {fmt_remote}\n");
    write_okay_data(stream, msg.as_bytes()).await?;
    Ok(())
}

async fn forward_connection(
    client: TcpStream,
    manager: &DeviceManager,
    remote_spec: &str,
) -> Result<()> {
    let serial = first_device_any(manager)
        .await
        .context("no device available for forward")?;
    let conn = manager.get(&serial).await.context("device vanished")?;
    let (writer, reader) = conn.open_stream(remote_spec).await?.split();
    proxy_stream(client, writer, reader).await
}

/// Proxy a single device-service stream: bridge client socket <-> device.
async fn proxy_device(stream: TcpStream, conn: &DeviceConnection, service: &str) -> Result<()> {
    let (writer, reader) = conn.open_stream(service).await?.split();
    proxy_stream(stream, writer, reader).await
}

async fn proxy_stream(stream: TcpStream, writer: StreamWriter, mut reader: StreamReader) -> Result<()> {
    let (mut cr, mut cw) = stream.into_split();
    let w = writer.clone();
    let t1 = tokio::spawn(async move {
        let mut buf = [0u8; 8192];
        loop {
            match cr.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.write(&buf[..n]).await.is_err() {
                        break;
                    }
                }
            }
        }
        w.close().await;
    });
    let t2 = tokio::spawn(async move {
        while let Some(data) = reader.read().await {
            debug!("proxy device->client {} bytes", data.len());
            if cw.write_all(&data).await.is_err() {
                break;
            }
        }
        debug!("proxy device->client stream ended");
    });
    let _ = tokio::join!(t1, t2);
    Ok(())
}

async fn first_device(manager: &DeviceManager, kind: ConnectionKind) -> Option<String> {
    manager
        .list()
        .await
        .into_iter()
        .find(|d| d.kind == kind)
        .map(|d| d.serial)
}

async fn first_device_any(manager: &DeviceManager) -> Option<String> {
    manager.list().await.into_iter().next().map(|d| d.serial)
}
