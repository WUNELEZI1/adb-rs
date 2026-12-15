//! Compile-only stub for non-Windows builds: enumeration is empty and
//! connecting reports a clear error, so protocol/i18n tests still run.

use crate::error::Result;
use std::sync::Arc;

use crate::auth::AuthKey;
use crate::transport::DeviceConnection;

#[derive(Clone)]
pub struct UsbDevice {
    pub serial: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

pub fn enumerate_usb() -> Result<Vec<UsbDevice>> {
    Ok(Vec::new())
}

pub fn connect_usb(_dev: &UsbDevice, _auth: Arc<AuthKey>) -> Result<(DeviceConnection, String)> {
    bail!("USB transport is only available on Windows builds")
}
