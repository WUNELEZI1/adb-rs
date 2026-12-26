//! Bulk IN/OUT pumps and the connect handshake for the WinUSB ADB transport.

use super::*;

/// Connect to a USB device and return a multiplexed [`DeviceConnection`] plus
/// the device's serial number.
pub fn connect_usb(dev: &UsbDevice, auth: Arc<AuthKey>) -> Result<(DeviceConnection, String)> {
    let serial = dev.serial.clone();
    let path = dev.device_name.clone();
    let bulk_in = dev.bulk_in;
    let bulk_out = dev.bulk_out;
    let max_packet_out = dev.bulk_out_mps;

    // Open + initialize on a blocking thread (WinUSB calls are synchronous).
    let shared = (move || -> Result<Arc<WinUsbHandle>> {
        let device = unsafe { open_device(&path) };
        if device == INVALID_HANDLE_VALUE {
            bail!(
                "open USB device failed (error {}) — is another adb daemon holding it?",
                unsafe { GetLastError() }
            );
        }
        let mut winusb: WINUSB_INTERFACE_HANDLE = std::ptr::null_mut();
        if unsafe { WinUsb_Initialize(device, &mut winusb) } != TRUE {
            let err = unsafe { GetLastError() };
            unsafe { CloseHandle(device) };
            bail!("WinUsb_Initialize failed (error {err})");
        }
        // Bound reads and writes so neither pump can block forever on a dead link.
        let read_timeout = READ_TIMEOUT_MS;
        let write_timeout = WRITE_TIMEOUT_MS;
        unsafe {
            WinUsb_SetPipePolicy(
                winusb,
                bulk_in,
                PIPE_TRANSFER_TIMEOUT,
                std::mem::size_of::<u32>() as u32,
                &read_timeout as *const u32 as *const core::ffi::c_void,
            );
            WinUsb_SetPipePolicy(
                winusb,
                bulk_out,
                PIPE_TRANSFER_TIMEOUT,
                std::mem::size_of::<u32>() as u32,
                &write_timeout as *const u32 as *const core::ffi::c_void,
            );
        }
        Ok(Arc::new(WinUsbHandle {
            device,
            winusb,
            bulk_in,
            bulk_out,
            alive: std::sync::atomic::AtomicBool::new(true),
        }))
    })()?;

    let (dev_tx, dev_rx) = mpsc::channel::<Vec<u8>>(1024);
    let (to_dev_tx, to_dev_rx) = mpsc::channel::<Vec<u8>>(1024);

    let reader_shared = shared.clone();
    std::thread::spawn(move || reader_loop(reader_shared, dev_tx));
    let writer_shared = shared.clone();
    std::thread::spawn(move || {
        writer_loop(writer_shared, max_packet_out, to_dev_rx);
    });

    let conn = spawn_connection(dev_rx, to_dev_tx, ADB_MAX_DATA_USB, auth)
        .context("spawn transport actor")?;
    Ok((conn, serial))
}

/// Bulk-IN reader thread: pumps device → actor byte stream.
///
/// ADB devices stall bulk-IN to mean "no data right now" — that is normal.
/// WinUSB clears the stall on the *next* IN request, so we simply re-submit;
/// only after repeated stalls do we issue `WinUsb_ResetPipe` as a fallback
/// (an unconditional reset makes some MediaTek firmware re-enumerate).
fn reader_loop(shared: Arc<WinUsbHandle>, dev_tx: mpsc::Sender<Vec<u8>>) {
    const STALL_CLEAR_THRESHOLD: u32 = 5;
    const GONE_RETRIES: u32 = 50;
    const GONE_BACKOFF: Duration = Duration::from_millis(50);

    let mut buf = vec![0u8; ADB_MAX_DATA_USB as usize];
    let mut stall_count = 0u32;
    let mut gone = 0u32;

    loop {
        if !shared.is_alive() {
            break;
        }
        let mut transferred = 0u32;
        let ok = unsafe {
            WinUsb_ReadPipe(
                shared.winusb,
                shared.bulk_in,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut transferred,
                std::ptr::null(),
            )
        };
        if ok == TRUE {
            stall_count = 0;
            gone = 0;
            if transferred == 0 {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            if dev_tx
                .blocking_send(buf[..transferred as usize].to_vec())
                .is_err()
            {
                break;
            }
            continue;
        }

        let err = unsafe { GetLastError() };
        match err {
            // Idle pipe: expected, just re-submit.
            ERROR_SEM_TIMEOUT => {}
            // Stall: re-submit first; reset only if it persists.
            ERROR_GEN_FAILURE => {
                stall_count += 1;
                if stall_count >= STALL_CLEAR_THRESHOLD {
                    debug!("usb bulk-in: stalled {stall_count}x; resetting pipe");
                    unsafe { WinUsb_ResetPipe(shared.winusb, shared.bulk_in) };
                    stall_count = 0;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            // Device vanishing (unplug / mode switch): retry briefly.
            ERROR_NOT_CONNECTED | ERROR_INVALID_HANDLE => {
                gone += 1;
                if gone >= GONE_RETRIES {
                    debug!("usb bulk-in: device gone after {gone} retries");
                    shared.mark_dead();
                    break;
                }
                std::thread::sleep(GONE_BACKOFF);
            }
            other => {
                debug!("usb bulk-in error {other}; retrying");
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    shared.mark_dead();
}

/// Bulk-OUT writer thread: pumps actor → device byte stream.
fn writer_loop(shared: Arc<WinUsbHandle>, max_packet: usize, to_dev_rx: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = to_dev_rx.blocking_recv() {
        if bytes.is_empty() {
            continue;
        }
        if let Err(e) = write_bulk_chunked(&shared, max_packet, &bytes) {
            debug!("usb bulk-out error {e}; tearing down connection");
            shared.mark_dead();
            return;
        }
    }
    shared.mark_dead();
}

/// Write `data` in `max_packet`-sized chunks, appending a ZLP when the total
/// length is a non-zero multiple of `max_packet` (ADB requirement).
fn write_bulk_chunked(shared: &WinUsbHandle, max_packet: usize, data: &[u8]) -> Result<()> {
    if !shared.is_alive() {
        bail!("USB transport closed");
    }
    let mps = max_packet.max(1);
    let mut offset = 0usize;
    while offset < data.len() {
        let end = (offset + mps).min(data.len());
        let chunk = &data[offset..end];
        let mut written = 0u32;
        let ok = unsafe {
            WinUsb_WritePipe(
                shared.winusb,
                shared.bulk_out,
                chunk.as_ptr(),
                chunk.len() as u32,
                &mut written,
                std::ptr::null(),
            )
        };
        if ok != TRUE {
            bail!("WinUsb_WritePipe failed (error {})", unsafe {
                GetLastError()
            });
        }
        offset += written.max(1) as usize;
    }
    if !data.is_empty() && data.len().is_multiple_of(mps) {
        let mut written = 0u32;
        let ok = unsafe {
            WinUsb_WritePipe(
                shared.winusb,
                shared.bulk_out,
                std::ptr::null(),
                0,
                &mut written,
                std::ptr::null(),
            )
        };
        if ok != TRUE {
            bail!("WinUsb_WritePipe(ZLP) failed (error {})", unsafe {
                GetLastError()
            });
        }
    }
    Ok(())
}

/// Read-only smoke test for the enumeration path; safe with no device.
#[cfg(test)]
mod tests {
    use super::enumerate_usb;
    #[test]
    fn enumerate_usb_runs_without_panic() {
        let res = enumerate_usb();
        assert!(res.is_ok(), "enumerate_usb errored: {:?}", res.err());
    }
}
