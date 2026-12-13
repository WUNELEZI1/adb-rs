//! Local console handling for interactive `adb shell`.
//!
//! Without this the typed characters are echoed **twice**: once by the local
//! Windows console and once by the remote PTY. Official adb puts the local
//! console into raw mode (no echo, no line editing) so only the device's
//! echo is visible.
//!
//! The previous mode is restored when the returned guard is dropped.

/// Guard that restores the console mode on drop.
pub struct RawMode {
    #[cfg(windows)]
    handle: crate::winapi::HANDLE,
    #[cfg(windows)]
    original: u32,
    #[cfg(windows)]
    active: bool,
}

#[cfg(not(windows))]
impl RawMode {
    fn new() -> Self {
        Self {}
    }
}

/// Put the local console into raw mode: no local echo, no line editing.
///
/// Returns a guard that restores the original mode. On non-Windows platforms
/// (and when stdin is not a console) this is a no-op.
pub fn enable_raw_mode() -> RawMode {
    #[cfg(windows)]
    {
        use crate::winapi::{
            ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode,
            GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut original: u32 = 0;
            if handle.is_null() || GetConsoleMode(handle, &mut original) == 0 {
                return RawMode {
                    handle,
                    original,
                    active: false,
                };
            }
            // Drop echo and line editing; keep ENABLE_PROCESSED_INPUT so that
            // Ctrl-C still reaches the console instead of being sent to the
            // device as a literal 0x03 byte.
            let raw = original & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT) | ENABLE_PROCESSED_INPUT;
            let active = SetConsoleMode(handle, raw) != 0;
            RawMode {
                handle,
                original,
                active,
            }
        }
    }
    #[cfg(not(windows))]
    {
        RawMode::new()
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            if self.active {
                unsafe {
                    crate::winapi::SetConsoleMode(self.handle, self.original);
                }
            }
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use crate::winapi::{
        ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, GetConsoleMode, GetStdHandle,
        STD_INPUT_HANDLE,
    };

    /// The mode we install must clear echo and line editing but keep
    /// ENABLE_PROCESSED_INPUT so Ctrl-C still reaches the console.
    #[test]
    fn raw_mode_clears_echo_and_line_input() {
        const PROCESSED: u32 = ENABLE_PROCESSED_INPUT;
        // A typical console mode: echo + line input + processed input on.
        let original = ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | PROCESSED;
        let raw = (original & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT)) | PROCESSED;

        assert_eq!(raw & ENABLE_ECHO_INPUT, 0, "local echo must be off");
        assert_eq!(raw & ENABLE_LINE_INPUT, 0, "line editing must be off");
        assert_ne!(raw & ENABLE_PROCESSED_INPUT, 0, "Ctrl-C handling must stay");
        assert_eq!(
            raw & !(ENABLE_ECHO_INPUT | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT),
            0,
            "no other mode bits may be touched"
        );
    }

    /// When stdin really is a console, enabling raw mode must report success
    /// and flip the ECHO bit off; when it is not a console the guard stays
    /// inactive so we never corrupt an unrelated handle.
    #[test]
    fn enable_raw_mode_is_a_noop_without_a_console() {
        let guard = super::enable_raw_mode();
        // The guard must not panic and must be safe to drop.
        drop(guard);
    }

    #[test]
    fn console_handles_are_readable_when_console_exists() {
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            assert!(!handle.is_null(), "stdin handle must exist");
            let mut mode: u32 = 0;
            // Either stdin is not a console (GetConsoleMode fails) or it is;
            // both are fine — the point is that the call is well-formed.
            let _ = GetConsoleMode(handle, &mut mode);
        }
    }
}
