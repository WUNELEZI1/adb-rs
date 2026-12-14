//! Host-level commands that only talk to the local server (`host:*` services):
//! `get-state`, `get-serialno`, `get-devpath`, `start-server`, `usb`, `reconnect`,
//! `attach`, `detach`.

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::Result;

pub fn get_state(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let data = client.host_command(&format!("host:get-state:{s}"))?;
    println!("{}", String::from_utf8_lossy(&data).trim());
    Ok(())
}

pub fn get_serialno(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    if let Some(s) = serial {
        println!("{s}");
        return Ok(());
    }
    let data = client.host_command("host:devices")?;
    let text = String::from_utf8_lossy(&data);
    let first = text
        .lines()
        .filter(|l| l.ends_with("device"))
        .filter_map(|l| l.split('\t').next())
        .next();
    println!("{}", first.unwrap_or("unknown"));
    Ok(())
}

pub fn get_devpath(client: &mut AdbClient, serial: Option<&str>) -> Result<()> {
    let s = resolve_serial(client, serial)?;
    let data = client.host_command(&format!("host:get-devpath:{s}"))?;
    println!("{}", String::from_utf8_lossy(&data).trim());
    Ok(())
}

pub fn start_server(_client: &mut AdbClient) -> Result<()> {
    // Constructing an AdbClient means the server is running (started automatically if needed).
    Ok(())
}

pub fn usb(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:usb")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn reconnect(client: &mut AdbClient, target: Option<&str>) -> Result<()> {
    let svc = match target.unwrap_or("") {
        "" => "host:reconnect".to_string(),
        t => format!("host:reconnect:{t}"),
    };
    let data = client.host_command(&svc)?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn attach(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:attach")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}

pub fn detach(client: &mut AdbClient) -> Result<()> {
    let data = client.host_command("host:detach")?;
    println!("{}", String::from_utf8_lossy(&data).trim_end());
    Ok(())
}
