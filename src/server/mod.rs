//! ADB server: listens on 127.0.0.1:5037 and dispatches client requests.

pub mod dispatcher;
pub mod listener;
pub mod packet;
pub mod parser;
mod proxy;
pub mod tracker;

pub use listener::run_server;

/// Default ADB server TCP port.
pub const ADB_SERVER_PORT: u16 = 5037;

/// Resolve the server port from the environment.
///
/// `ANDROID_ADB_SERVER_PORT` overrides the default in AOSP adb as well, which
/// is what lets integration tests run an isolated daemon without colliding
/// with whatever already owns 5037. Invalid or zero values fall back.
pub fn server_port() -> u16 {
    parse_server_port(std::env::var("ANDROID_ADB_SERVER_PORT").ok().as_deref())
}

fn parse_server_port(raw: Option<&str>) -> u16 {
    raw.and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(ADB_SERVER_PORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_override_parses_and_falls_back() {
        assert_eq!(parse_server_port(None), 5037);
        assert_eq!(parse_server_port(Some("5038")), 5038);
        assert_eq!(parse_server_port(Some(" 6000 ")), 6000);
        assert_eq!(parse_server_port(Some("0")), 5037);
        assert_eq!(parse_server_port(Some("not-a-port")), 5037);
        assert_eq!(parse_server_port(Some("99999")), 5037);
    }
}
