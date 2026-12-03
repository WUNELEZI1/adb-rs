//! 自实现错误类型与 `Context`，替代 `anyhow` 依赖。
//!
//! 保留 anyhow 的核心易用性：任意标准错误经 `?` 透传；`bail!`/`anyhow!`
//! 按 `format!` 语法构造消息；`.context("...")` 添加上下文。零外部依赖。

use std::fmt;

/// 通用错误：包装任意实现了 `std::error::Error` 的错误，或一条消息。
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
    /// 由消息构造错误（等效于 `anyhow!`）。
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
/// 任意标准错误 -> `Error`，使 `?` 对 io/parse 等错误直接生效。
impl<E: std::error::Error + Send + Sync + 'static> From<E> for Error {
    fn from(e: E) -> Self {
        Error { inner: Box::new(e) }
    }
}

/// 结果别名（替代 `crate::error::Result`）。
pub type Result<T> = std::result::Result<T, Error>;

/// 为 `Result` 添加上下文（替代 `crate::error::Context`）。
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
