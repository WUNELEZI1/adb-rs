//! `adb devices`

use crate::error::Result;

use crate::client::AdbClient;

pub async fn run(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:devices").await?;
    print!("{}", String::from_utf8_lossy(&data));
    Ok(())
}
