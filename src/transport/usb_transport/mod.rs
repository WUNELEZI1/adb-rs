//! USB transport: talks to an ADB device over WinUSB.
//!
//! Windows-only by design: the device interface is enumerated with SetupAPI and
//! driven through WinUSB (`winusb.dll`) using our own FFI declarations in
//! [`crate::winapi`] — no `libusb`, no `AdbWinApi.dll`, no third-party crate.
//!
//! Non-Windows builds get a compile-only stub (enumeration returns an empty
//! list) so the pure protocol/i18n logic can still be unit-tested in CI.
//! Windows is the only supported target.

#[cfg(not(windows))]
mod stub;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
pub use stub::{UsbDevice, connect_usb, enumerate_usb};
#[cfg(windows)]
pub use win::{UsbDevice, connect_usb, enumerate_usb};
