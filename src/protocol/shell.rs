//! `shell:` service helpers.

/// Build the `shell:<command>` service string.
pub fn shell_service(command: &str) -> String {
    format!("shell:{command}")
}
