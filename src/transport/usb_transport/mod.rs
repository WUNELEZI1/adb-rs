//! USB transport: native WinUSB on Windows, `nusb` on Linux/macOS.
//!
//! Windows keeps the hand-written SetupAPI + WinUSB (`winusb.dll`) path as the
//! high-speed native backend (no `libusb`, no `AdbWinApi.dll`). Other platforms
//! use nusb's pure-Rust usbfs/IOKit backend. Both feed the same ADB actor.

#[cfg(not(windows))]
mod nusb_backend;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
pub use nusb_backend::{UsbDevice, connect_usb, enumerate_usb};
#[cfg(windows)]
pub use win::{UsbDevice, connect_usb, enumerate_usb};
