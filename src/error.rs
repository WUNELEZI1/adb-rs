//! A self-contained error type and `Context`, replacing the `anyhow` dependency.
//!
//! Keeps anyhow's core ergonomics: any std error propagates via `?`; `bail!`/`anyhow!`
//! build messages with `format!` syntax; `.context("...")` adds context. Zero external deps.

use std::fmt;

/// Generic error: wraps any `std::error::Error` or a plain message.
pub struct Error {
    inner: Box<dyn std::error::Error + Send + Sync>,
}

struct MsgError(String);

impl fmt::Display for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl fmt::Debug for MsgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("MsgError").field(&self.0).finish()
    }
}
impl std::error::Error for MsgError {}

impl Error {
    /// Underlying cause, when the error was built from a `std::error::Error`.
    pub fn source_chain(&self) -> Option<&(dyn std::error::Error + 'static)> {
        std::error::Error::source(self.inner.as_ref())
    }

    /// Build an error from a message (equivalent to `anyhow!`).
    pub fn msg(s: impl Into<String>) -> Self {
        Error {
            inner: Box::new(MsgError(s.into())),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.inner)
    }
}
/// Any std error -> `Error`, so `?` works directly for io/parse errors.
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Error { inner: Box::new(e) }
    }
}

/// Result alias (replaces `crate::error::Result`).
pub type Result<T> = std::result::Result<T, Error>;

/// Add context to `Result` (replaces `crate::error::Context`).
pub trait Context<T> {
    fn context<C: fmt::Display>(self, ctx: C) -> Result<T>;
    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T>;
}

impl<T> Context<T> for Option<T> {
    fn context<C: fmt::Display>(self, ctx: C) -> Result<T> {
        self.ok_or_else(|| Error::msg(ctx.to_string()))
    }

    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.ok_or_else(|| Error::msg(f().to_string()))
    }
}

impl<T, E: fmt::Display> Context<T> for std::result::Result<T, E> {
    fn context<C: fmt::Display>(self, ctx: C) -> Result<T> {
        self.map_err(|e| Error::msg(format!("{ctx}: {e}")))
    }

    fn with_context<C: fmt::Display, F: FnOnce() -> C>(self, f: F) -> Result<T> {
        self.map_err(|e| Error::msg(format!("{}: {e}", f())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_wraps_message() {
        let e: Result<()> = Err(Error::msg("inner"));
        let e = e.context("outer").unwrap_err().to_string();
        assert_eq!(e, "outer: inner");
    }

    #[test]
    fn option_context() {
        let v: Option<u8> = None;
        assert_eq!(v.context("missing").unwrap_err().to_string(), "missing");
        let v = Some(7u8);
        assert_eq!(v.context("missing").unwrap(), 7);
    }

    #[test]
    fn from_std_error() {
        let io = std::io::Error::other("boom");
        let e: Error = io.into();
        assert!(e.to_string().contains("boom"));
    }
}
