//! `adb sync [-l] [partition...]` — push a built product tree (`$ANDROID_PRODUCT_OUT`)
//! to the device with `--sync` semantics.

use std::path::Path;

use crate::client::AdbClient;
use crate::command::resolve_serial;
use crate::error::{Context, Result};

pub fn run(
    client: &mut AdbClient,
    serial: Option<&str>,
    list: bool,
    partitions: &[String],
) -> Result<()> {
    let root = std::env::var("ANDROID_PRODUCT_OUT")
        .context("ANDROID_PRODUCT_OUT is not set (adb sync needs a built product tree)")?;
    let s = resolve_serial(client, serial)?;
    let parts: Vec<String> = if partitions.is_empty() {
        ["system", "vendor", "product", "system_ext", "data"]
            .iter()
            .map(|p| p.to_string())
            .collect()
    } else {
        partitions.to_vec()
    };

    for part in parts {
        let local = Path::new(&root).join(&part);
        if !local.is_dir() {
            continue;
        }
        let remote = if part == "data" {
            "/data".to_string()
        } else {
            format!("/{part}")
        };
        if list {
            for entry in walk_files(&local) {
                println!("{}", entry.display());
            }
            continue;
        }
        eprintln!("syncing {part} -> {remote}");
        crate::command::push::run(
            client,
            Some(&s),
            &[local.to_string_lossy().into_owned()],
            &remote,
            crate::command::push::PushOpts {
                sync: true,
                compress: false,
                dry_run: false,
            },
        )?;
    }
    Ok(())
}

/// Recursively list all files under a directory (for `sync -l`).
fn walk_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&d) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(p);
                }
            }
        }
    }
    out
}
