//! `adb devices`

use crate::error::Result;

use crate::client::AdbClient;

pub fn run(client: &mut AdbClient, long: bool) -> Result<()> {
    let data = client.host_command(if long {
        "host:devices-l"
    } else {
        "host:devices"
    })?;
    let text = String::from_utf8_lossy(&data);
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("List of devices") {
            println!("{}", crate::log::dim(line));
            continue;
        }
        // `<serial>\t<state>[ product:.. model:..]`: colour the serial and state,
        // keep the rest dim so a long listing stays readable.
        match line.split_once('\t') {
            Some((serial, rest)) => {
                let (state, tail) = match rest.split_once(' ') {
                    Some((state, tail)) => (state, format!(" {}", crate::log::dim(tail))),
                    None => (rest, String::new()),
                };
                let painted = if state == "device" {
                    crate::log::green(state)
                } else if state == "offline" || state == "unauthorized" {
                    crate::log::red(state)
                } else {
                    crate::log::cyan(state)
                };
                println!("{}\t{}{}", crate::log::cyan(serial), painted, tail);
            }
            None => println!("{line}"),
        }
    }
    Ok(())
}
