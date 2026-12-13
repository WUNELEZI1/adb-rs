//! Transfer progress bar for `push` / `pull`.
//!
//! Official adb prints one `NN% /path` line per file and updates it in place.
//! We do the same, but only when stdout/stderr is a terminal: when the output
//! is redirected to a file or a pipe, a stream of `\r`-updated lines would
//! pollute the log, so we fall back to a single summary line.

use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// Shared byte counter fed by the protocol layer's progress callback.
#[derive(Clone, Default)]
pub struct Progress {
    done: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    interactive: bool,
    label: String,
}

impl Progress {
    /// Create a progress tracker for `label` with an expected `total` size.
    ///
    /// `total` is 0 when the size is unknown; the bar then shows only the
    /// transferred byte count.
    pub fn new(label: impl Into<String>, total: u64) -> Self {
        let interactive = std::io::stderr().is_terminal();
        Self {
            done: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(total)),
            stop: Arc::new(AtomicBool::new(false)),
            interactive,
            label: label.into(),
        }
    }

    /// A tracker whose total size is not known in advance.
    pub fn unknown(label: impl Into<String>) -> Self {
        Self::new(label, 0)
    }

    /// Set the expected total (e.g. after a STAT revealed the real size).
    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// Add `n` transferred bytes.
    pub fn add(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }

    /// Finish the bar: clear the in-place line and print a final summary.
    pub fn finish(&self) {
        if self.stop.swap(true, Ordering::Relaxed) {
            return;
        }
        if !self.interactive {
            return;
        }
        let mut err = std::io::stderr();
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let _ = write!(err, "\r\x1b[2K");
        let _ = writeln!(
            err,
            "{}: {}{}",
            self.label,
            human_bytes(done),
            if total > 0 {
                format!("/{}", human_bytes(total))
            } else {
                String::new()
            }
        );
        let _ = err.flush();
    }

    /// Render the bar once. Called by the protocol layer's progress callback.
    pub fn tick(&self) {
        if !self.interactive || self.stop.load(Ordering::Relaxed) {
            return;
        }
        let done = self.done.load(Ordering::Relaxed);
        let total = self.total.load(Ordering::Relaxed);
        let mut err = std::io::stderr();
        let _ = write!(err, "\r\x1b[2K");
        if total > 0 {
            let pct = (done as f64 / total as f64 * 100.0).min(100.0);
            let filled = ((pct / 5.0).round() as usize).min(20);
            let bar: String = "#".repeat(filled) + &"-".repeat(20 - filled);
            let _ = write!(
                err,
                "[{bar}] {pct:3.0}% {}/{}",
                human_bytes(done),
                human_bytes(total)
            );
        } else {
            let _ = write!(err, "{}: {}", self.label, human_bytes(done));
        }
        let _ = err.flush();
    }
}

/// Shared state for a transfer: byte counters, the progress bar and the
/// skipped-file count. Bundled into one struct so the recursive push/pull
/// helpers do not need a growing argument list.
pub struct Transfer {
    /// Bytes transferred so far.
    total: std::sync::atomic::AtomicU64,
    /// Files skipped by `--sync`.
    pub skipped: u64,
    bar: Progress,
}

impl Transfer {
    /// Create a transfer tracker.
    pub fn new(label: &str) -> Self {
        Self {
            total: std::sync::atomic::AtomicU64::new(0),
            skipped: 0,
            bar: Progress::unknown(label),
        }
    }

    /// Bytes transferred so far.
    pub fn total(&self) -> u64 {
        self.total.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Record `n` transferred bytes and refresh the bar.
    ///
    /// Takes `&self` so the progress callback can be a plain closure.
    pub fn advance(&self, n: u64) {
        self.total
            .fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        self.bar.add(n);
        self.bar.tick();
    }

    /// Record one skipped file.
    pub fn skip(&mut self) {
        self.skipped += 1;
    }

    /// Finish the bar.
    pub fn finish(&self) {
        self.bar.finish();
    }
}

/// Format a byte count the way adb does (`1.0 MiB`, `512 B`).
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", UNITS[i])
}

/// Format a duration compactly (`0.42s`, `1m 03s`).
pub fn human_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.0}ms", d.as_millis())
    } else if secs < 60.0 {
        format!("{secs:.2}s")
    } else {
        let m = (secs / 60.0).floor() as u64;
        let s = (secs - m as f64 * 60.0).round() as u64;
        format!("{m}m {s:02}s")
    }
}

/// Transfer rate in bytes per second, rendered for humans.
pub fn human_rate(bytes: u64, elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs_f64();
    if secs <= 0.0 {
        return "-".into();
    }
    format!("{}/s", human_bytes((bytes as f64 / secs) as u64))
}

/// RAII timer that reports the elapsed time when dropped.
///
/// The guard prints on drop unless it was silenced with
/// [`silent`](Self::silent); use [`report`](Self::report) to print early.
pub struct Elapsed {
    label: &'static str,
    start: Instant,
    reported: bool,
    silent: bool,
}

impl Elapsed {
    /// Start timing `label`.
    pub fn start(label: &'static str) -> Self {
        Self {
            label,
            start: Instant::now(),
            reported: false,
            silent: false,
        }
    }

    /// Suppress the drop-time report (the caller prints its own summary).
    pub fn silent(mut self) -> Self {
        self.silent = true;
        self
    }

    /// Elapsed time so far.
    pub fn elapsed(&self) -> std::time::Duration {
        self.start.elapsed()
    }

    /// Print the elapsed time now (and suppress the drop-time report).
    pub fn report(&mut self) {
        if self.reported || self.silent {
            return;
        }
        self.reported = true;
        eprintln!("done in {}", human_duration(self.start.elapsed()));
    }
}

impl Drop for Elapsed {
    fn drop(&mut self) {
        if !self.reported && !self.silent {
            eprintln!("done in {}", human_duration(self.start.elapsed()));
        }
    }
}
