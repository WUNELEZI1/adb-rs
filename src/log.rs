//! Self-contained logging: levels, colours, elapsed timestamps.
//!
//! Output always goes to stderr, so it never mixes with command data (`devices`, `shell`, ...).
//! Colour is enabled only when stderr is a terminal, `NO_COLOR` is unset and the terminal is
//! not `dumb`; on Windows the console is switched to VT mode first, otherwise the escape
//! sequences would show up as literal text.
//!
//! Levels: `-d` / `--debug` enables everything down to TRACE, `RUST_LOG=<level>` overrides it.

use std::io::IsTerminal;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
    Trace = 4,
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
static COLOR: AtomicBool = AtomicBool::new(false);
static START: OnceLock<std::time::Instant> = OnceLock::new();

/// Initialize the log level. Enabled by `--debug` or `RUST_LOG` containing `debug`/`trace`.
pub fn init(debug: bool) {
    let env = std::env::var("RUST_LOG")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let level = if debug || env.contains("trace") {
        // A single flag should show everything, so --debug maps to TRACE.
        Level::Trace
    } else if env.contains("debug") {
        Level::Debug
    } else if env.contains("warn") {
        Level::Warn
    } else if env.contains("error") {
        Level::Error
    } else {
        Level::Info
    };
    LEVEL.store(level as u8, Ordering::Relaxed);
    COLOR.store(color_supported(), Ordering::Relaxed);
}

/// Whether debug-level logging is currently enabled.
pub fn debug_enabled() -> bool {
    LEVEL.load(Ordering::Relaxed) >= Level::Debug as u8
}

pub fn color_enabled() -> bool {
    COLOR.load(Ordering::Relaxed)
}

/// Elapsed time since the first log line, so a run can be profiled by eye.
fn stamp() -> String {
    let start = START.get_or_init(std::time::Instant::now);
    format!("[{:>9.3}s]", start.elapsed().as_secs_f64())
}

/// Emit one record. `module` is usually `module_path!()`, shortened to its last segment.
pub fn emit(level: Level, module: &str, msg: &str) {
    if level as u8 > LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let short = module.rsplit("::").next().unwrap_or(module);
    let ts = stamp();
    let (tag, color) = match level {
        Level::Error => ("ERROR", "\x1b[1;31m"),
        Level::Warn => (" WARN", "\x1b[1;33m"),
        Level::Info => (" INFO", "\x1b[1;36m"),
        Level::Debug => ("DEBUG", "\x1b[1;34m"),
        Level::Trace => ("TRACE", "\x1b[90m"),
    };
    // A daemon's stderr can go away when the client's terminal closes; a failed
    // write must never take the server down, so ignore the result.
    use std::io::Write;
    let mut err = std::io::stderr();
    if color_enabled() {
        let _ = writeln!(
            err,
            "\x1b[90m{ts}\x1b[0m {color}{tag}\x1b[0m \x1b[35m{short:<16}\x1b[0m {msg}"
        );
    } else {
        let _ = writeln!(err, "{ts} {tag} {short:<16} {msg}");
    }
}

/// Green: success lines.
pub fn green(s: &str) -> String {
    paint(s, "1;32")
}

/// Red: failures.
pub fn red(s: &str) -> String {
    paint(s, "1;31")
}

/// Cyan: identifiers and counts.
pub fn cyan(s: &str) -> String {
    paint(s, "1;36")
}

/// Dim: secondary detail.
pub fn dim(s: &str) -> String {
    paint(s, "90")
}

fn paint(s: &str, code: &str) -> String {
    if color_enabled() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

fn color_supported() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    if std::env::var("TERM").map(|t| t == "dumb").unwrap_or(false) {
        return false;
    }
    if !std::io::stderr().is_terminal() {
        return false;
    }
    #[cfg(windows)]
    enable_vt();
    true
}

/// Windows consoles need to be told to interpret ANSI escapes.
#[cfg(windows)]
fn enable_vt() {
    const STD_ERROR_HANDLE: u32 = 0xFFFF_FFF4;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
        fn GetConsoleMode(handle: *mut core::ffi::c_void, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: *mut core::ffi::c_void, mode: u32) -> i32;
    }
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        let mut mode = 0u32;
        if GetConsoleMode(handle, &mut mode) != 0 {
            SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
        }
    }
}

#[macro_export]
macro_rules! trace {
    ($($arg:tt)*) => {{
        $crate::log::emit($crate::log::Level::Trace, module_path!(), &format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {{
        $crate::log::emit($crate::log::Level::Debug, module_path!(), &format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => {{
        $crate::log::emit($crate::log::Level::Info, module_path!(), &format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => {{
        $crate::log::emit($crate::log::Level::Warn, module_path!(), &format!($($arg)*));
    }};
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => {{
        $crate::log::emit($crate::log::Level::Error, module_path!(), &format!($($arg)*));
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
