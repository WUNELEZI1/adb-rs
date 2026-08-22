//! Utility helpers shared across the crate.

pub mod hex;

use std::path::PathBuf;
use std::time::Duration;

/// Location for the persisted ADB RSA key used by `adb-rs`.
///
/// IMPORTANT: this is deliberately kept SEPARATE from Google's adb key
/// (`~/.android/adbkey`) so that running `adb-rs` never clobbers or corrupts an
/// existing `adb` installation's credentials. The device will authorize this
/// key independently (one-time on-device prompt, just like a second `adb`).
pub fn adb_key_path() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("adb-rs").join("adbkey");
    }
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(home).join(".adb-rs").join("adbkey");
    }
    PathBuf::from(".adb-rs").join("adbkey")
}

/// Location of Google's `adb` RSA key (`~/.android/adbkey`). `adb-rs` reads
/// this *read-only* (when present) so it can reuse an already-authorized device
/// credential without spawning `adb.exe` or modifying the file.
pub fn real_adb_key_path() -> PathBuf {
    if let Some(h) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        return PathBuf::from(h).join(".android").join("adbkey");
    }
    PathBuf::from(".android").join("adbkey")
}

/// A short host/user tag used in the ADB connection banner and key comment.
pub fn host_tag() -> String {
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string());
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "host".to_string());
    format!("{user}@{host}")
}

/// Global command timeout applied to most blocking operations.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// CRC32
// ---------------------------------------------------------------------------
// ADB verifies the `data_crc32` field of every inbound transport packet via
// `check_data()` and silently drops any packet whose CRC does not match. The
// reference value is the standard IEEE 802.3 CRC-32 (polynomial 0xEDB88320,
// init 0xffffffff, reflected, final XOR 0xffffffff), computed over the *data*
// payload only — equivalent to adb's `crc32(0, data, len)`. Computing it
// correctly is mandatory: a zero CRC (which several naive implementations
// default to) makes `adbd` discard the packet and never reply, presenting as a
// silent "connection established but no output" failure.

/// Build the reflected CRC-32 lookup table at compile time.
const fn build_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC_TABLE: [u32; 256] = build_crc_table();

/// Standard CRC-32 (IEEE 802.3) over `data`. Matches ADB's data checksum.
pub fn adb_crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{A_CNXN, ADB_MAX_DATA_USB, ADB_VERSION, AdbMessage};

    #[test]
    fn crc32_matches_standard_ieee() {
        // Canonical CRC-32 check value for the ASCII string "123456789".
        assert_eq!(adb_crc32(b"123456789"), 0xCBF4_3926);
        // Empty input yields the standard initial/final XOR result.
        assert_eq!(adb_crc32(b""), 0x0000_0000);
        // Known vector: CRC32("abc") = 0x352441C2.
        assert_eq!(adb_crc32(b"abc"), 0x3524_41C2);
    }

    #[test]
    fn cnxn_encode_sets_correct_data_crc() {
        // The CNXN frame must carry a real CRC32 of its banner payload, not 0.
        // Before this fix the field was hardcoded to 0, which makes `adbd`
        // silently drop the packet (check_data) and never reply — the original
        // "connected but no output" bug.
        let banner = b"host::\0";
        let msg = AdbMessage::new(A_CNXN, ADB_VERSION, ADB_MAX_DATA_USB, banner.to_vec());
        let wire = msg.encode();
        // data_crc32 lives at bytes [16..20].
        let crc = u32::from_le_bytes(wire[16..20].try_into().unwrap());
        assert_eq!(crc, adb_crc32(banner));
        assert_ne!(crc, 0);
    }
}
