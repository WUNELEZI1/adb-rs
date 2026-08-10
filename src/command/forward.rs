//! `adb forward <local> <remote>`

use anyhow::Context;
use anyhow::Result;

use crate::client::AdbClient;

pub async fn run(client: &mut AdbClient, local: &str, remote: &str) -> Result<()> {
    let _ = local
        .parse::<u16>()
        .with_context(|| format!("invalid local port: {local}"))?;
    let _ = remote
        .parse::<u16>()
        .with_context(|| format!("invalid remote port: {remote}"))?;
    let spec = format!("tcp:{local};tcp:{remote}");
    let data = client.host_command(&format!("host:forward:{spec}")).await?;
    print!("{}", String::from_utf8_lossy(&data));
    Ok(())
}
