//! `exec:` service helpers (binary output, no shell processing).

/// Build the `exec:<command>` service string.
pub fn exec_service(command: &str) -> String {
    format!("exec:{command}")
}
