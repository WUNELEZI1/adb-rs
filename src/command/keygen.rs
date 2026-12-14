//! `adb keygen <file>` — generate an ADB RSA keypair (`<file>` and `<file>.pub`).

use std::path::Path;

use crate::auth::AuthKey;
use crate::error::Result;

pub fn run(file: &str) -> Result<()> {
    AuthKey::generate_to(Path::new(file))?;
    println!("wrote {file} and {file}.pub");
    Ok(())
}
