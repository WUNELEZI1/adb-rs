//! `adb devices`

use crate::error::Result;

use crate::client::AdbClient;

pub fn run(client: &mut AdbClient, long: bool) -> Result<()> {
    let data = client.host_command(if long {
        "host:devices-l"
    } else {
        "host:devices"
    })?;
    print!("{}", String::from_utf8_lossy(&data));
    Ok(())
}
