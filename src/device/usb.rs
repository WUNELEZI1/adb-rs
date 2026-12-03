//! USB device discovery (thin wrapper over the transport-layer enumerator).

use crate::error::Result;
use std::sync::Arc;

use crate::auth::AuthKey;
use crate::transport::DeviceConnection;
use crate::transport::usb_transport::{UsbDevice, connect_usb, enumerate_usb};

/// Enumerate attached ADB USB devices.
pub async fn discover_usb() -> Result<Vec<UsbDevice>> {
    enumerate_usb().await
}

/// Connect to a specific USB device and return a multiplexed connection
/// together with the device's real serial number.
pub async fn connect_usb_device(
    dev: &UsbDevice,
    auth: Arc<AuthKey>,
) -> Result<(DeviceConnection, String)> {
    connect_usb(dev, auth).await
}
