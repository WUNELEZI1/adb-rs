//! `adb devices`

use crate::error::Result;

use crate::client::AdbClient;

pub fn run(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:devices")?;
    print!("{}", String::from_utf8_lossy(&data));
    Ok(())
}
