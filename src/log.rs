//! 自实现日志（替代 `tracing` + `tracing-subscriber`）。
//!
//! 只有四档宏，输出到 stderr（不污染 `devices`/`shell` 等数据输出）。
//! `--debug` 或 `RUST_LOG=debug` 打开 debug 级；其余级别始终输出。

use std::sync::atomic::{AtomicBool, Ordering};

static DEBUG: AtomicBool = AtomicBool::new(false);

/// 初始化日志级别。`--debug` 或环境变量 `RUST_LOG` 含 `debug` 时打开。
pub fn init(debug: bool) {
    let env = std::env::var("RUST_LOG").unwrap_or_default();
    DEBUG.store(
        debug || env.to_ascii_lowercase().contains("debug"),
        Ordering::Relaxed,
    );
}

/// 当前是否输出 debug 级日志。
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

/// `bail!`：提前返回一条消息错误。
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::error::Error::msg(format!($($arg)*)))
    };
}

/// `anyhow!`：构造一条消息错误。
#[macro_export]
macro_rules! anyhow {
    ($($arg:tt)*) => {
        $crate::error::Error::msg(format!($($arg)*))
    };
}
