//! Self-contained logging (replaces `tracing` + `tracing-subscriber`).
//!
//! Only four macros; output goes to stderr so it never pollutes data output such as `devices`/`shell`.
//! `--debug` or `RUST_LOG=debug` enables debug level; other levels are always emitted.

use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);

/// Initialize the log level. Enabled by `--debug` or `RUST_LOG` containing `debug`.
pub fn init(debug: bool) {
    let env = std::env::var("RUST_LOG").unwrap_or_default();
    DEBUG.store(
        debug || env.to_ascii_lowercase().contains("debug"),
        Ordering::Relaxed,
    );
}

/// Whether debug-level logging is currently enabled.
pub fn debug_enabled() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {{
        if $crate::log::debug_enabled() {
            eprintln!("[debug] {}", format!($($arg)*));
        }
    }};
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {{
        eprintln!("[info] {}", format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {{
        eprintln!("[warn] {}", format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => {{
        eprintln!("[error] {}", format!($($arg)*));
    }};
}

/// `bail!`: return a message error early.
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::Error::msg(format!($($arg)*)))
    };
}

/// `anyhow!`: construct a message error.
#[macro_export]
macro_rules! anyhow {
    ($($arg:tt)*) => {
        $crate::error::Error::msg(format!($($arg)*))
    };
}
