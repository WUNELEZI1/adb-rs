//! Reverse-stream bridge: connects a device-initiated (`A_OPEN`) stream to a
//! host-side TCP target and pumps bytes in both directions.

use crate::runtime::mpsc;
use std::io::{Read, Write};
use std::net::TcpStream;

use super::stream::ActorCmd;

pub(super) fn bridge_reverse(
    local_id: u32,
    spec: &str,
    out_tx: mpsc::Sender<(u32, Vec<u8>)>,
    cmd_tx: mpsc::Sender<ActorCmd>,
    in_rx: mpsc::Receiver<Option<Vec<u8>>>,
) {
    let sock = match TcpStream::connect(spec) {
        Ok(s) => {
            let _ = s.set_nodelay(true);
            s
        }
        Err(e) => {
            warn!("reverse connect to {spec} failed: {e:#}");
            let _ = cmd_tx.send(ActorCmd::CloseStream { local_id });
            return;
        }
    };
    let mut sw = sock;
    let mut sr = match sw.try_clone() {
        Ok(s) => s,
        Err(e) => {
            warn!("reverse connect to {spec} failed to clone socket: {e}");
            let _ = cmd_tx.send(ActorCmd::CloseStream { local_id });
            return;
        }
    };
    let w = out_tx.clone();
    let c = cmd_tx.clone();
    let t1 = std::thread::spawn(move || {
        let mut buf = [0u8; 16384];
        loop {
            match sr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if w.send((local_id, buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
            }
        }
        let _ = c.send(ActorCmd::CloseStream { local_id });
    });
    let t2 = std::thread::spawn(move || {
        while let Some(Some(data)) = in_rx.recv() {
            if sw.write_all(&data).is_err() {
                break;
            }
        }
        let _ = sw.shutdown(std::net::Shutdown::Write);
    });
    let _ = t1.join();
    let _ = t2.join();
}
