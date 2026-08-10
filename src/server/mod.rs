//! ADB server: listens on 127.0.0.1:5037 and dispatches client requests.

pub mod dispatcher;
pub mod listener;
pub mod packet;
pub mod parser;

pub use listener::run_server;

/// Default ADB server TCP port.
pub const ADB_SERVER_PORT: u16 = 5037;
