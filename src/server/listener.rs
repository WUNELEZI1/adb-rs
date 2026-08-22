//! TCP listener and connection management for the ADB server.

use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::Notify;
use tracing::{error, info};

use crate::device::DeviceManager;
use crate::server::ADB_SERVER_PORT;
use crate::server::dispatcher;

/// Run the ADB server until `kill-server` is received or the process exits.
///
/// `shutdown` is shared with the caller so that `kill-server` can also stop the
/// top-level task (otherwise the process would keep running, waiting for ^C).
pub async fn run_server(manager: DeviceManager, shutdown: Arc<Notify>) -> anyhow::Result<()> {
    // Start USB hotplug monitoring (shares the shutdown signal so a Ctrl-C or
    // `kill-server` also stops the background refresh loop).
    manager.start_monitor(shutdown.clone());

    let listener = match TcpListener::bind(("127.0.0.1", ADB_SERVER_PORT)).await {
        Ok(l) => l,
        Err(e) => {
            // The classic cause is another ADB daemon (Google's `adb.exe` or a
            // previous `adb-rs` instance) already bound 5037. Give a clear hint
            // instead of a cryptic "address in use".
            error!(
                "failed to bind 127.0.0.1:{ADB_SERVER_PORT}: {e}. \
                 Another ADB daemon (adb.exe or a stale adb-rs) is likely already \
                 using port 5037. Run `adb kill-server` (or stop the other daemon) first."
            );
            return Err(e.into());
        }
    };
    info!("adb-rs server listening on 127.0.0.1:{ADB_SERVER_PORT}");

    loop {
        tokio::select! {
            accept = listener.accept() => {
                match accept {
                    Ok((stream, _)) => {
                        let mgr = manager.clone();
                        let sd = shutdown.clone();
                        tokio::spawn(async move {
                            if let Err(e) = dispatcher::handle_connection(stream, mgr, sd).await {
                                error!("connection error: {e:#}");
                            }
                        });
                    }
                    Err(e) => error!("accept error: {e}"),
                }
            }
            _ = shutdown.notified() => {
                info!("adb-rs server shutting down");
                break;
            }
        }
    }
    Ok(())
}
