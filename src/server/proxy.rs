//! Byte-stream proxy between a host-side TCP socket and a device service
//! stream (used for `transport:` services and `forward` connections).

use crate::error::Result;
use crate::transport::{DeviceConnection, StreamReader, StreamWriter, TryRead};
use std::io::{Read, Write};
use std::net::TcpStream;

/// Proxy a single device-service stream: bridge client socket <-> device.
pub(super) fn proxy_device(
    stream: TcpStream,
    conn: &DeviceConnection,
    service: &str,
) -> Result<()> {
    let (writer, reader) = conn.open_stream(service)?.split();
    proxy_stream(stream, writer, reader)
}

pub(super) fn proxy_stream(
    stream: TcpStream,
    writer: StreamWriter,
    mut reader: StreamReader,
) -> Result<()> {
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
