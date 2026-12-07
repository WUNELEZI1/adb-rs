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
// ADB data checksum ("data_crc32" in the wire header)
// ---------------------------------------------------------------------------
// AOSP's `check_data()` validates this field on every packet for protocol
// versions *older* than `A_VERSION_SKIP_CHECKSUM`. Despite the historical
// field name `data_crc32`, the value is NOT a CRC-32: AOSP's `adb_crc32()` is
// simply the wrapping sum of all payload bytes:
//
//     uint32_t adb_crc32(const void* data, size_t len) {
//         uint32_t sum = 0;
//         const uint8_t* p = data;
//         while (len--) sum += *p++;
//         return sum;
//     }
//
// This was the single root cause of "adb-rs cannot connect to Android 5.0/8.1
// emulators": we sent a real IEEE CRC-32, so legacy adbd (which still checks)
// dropped every frame during the handshake. Android 11/16 declare
// `A_VERSION_SKIP_CHECKSUM` and ignore the field entirely, which masked the
// bug during earlier testing. Verified against official adb: for the exact
// official CNXN banner, sum(bytes) == 0x701d, matching adb's wire value.

/// AOSP's ADB data checksum: the wrapping sum of `data`'s bytes.
///
/// The wire header still calls this `data_crc32` for historical reasons. It is
/// a plain byte sum — see the module comment above. Peers at
/// `A_VERSION_SKIP_CHECKSUM` or newer ignore it; legacy peers validate it.
pub fn adb_checksum(data: &[u8]) -> u32 {
    data.iter().fold(0u32, |sum, &b| sum.wrapping_add(b as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport::{A_CNXN, ADB_MAX_DATA_USB, ADB_VERSION, AdbMessage};

    #[test]
    fn checksum_is_byte_sum() {
        assert_eq!(adb_checksum(b""), 0);
        assert_eq!(
            adb_checksum(b"abc"),
            b'a' as u32 + b'b' as u32 + b'c' as u32
        );
        // 256 * 0xff exercises wrapping without overflowing the summation type.
        assert_eq!(adb_checksum(&[0xff; 256]), 0xff * 256);
    }

    #[test]
    fn cnxn_encode_sets_aosp_data_checksum() {
        // AOSP's data_check is a byte sum, NOT IEEE CRC-32. This is the exact
        // value official adb writes for its CNXN banner (captured on-wire as
        // 0x701d). Regression guard for the legacy-device handshake bug.
        let banner = b"host::\0";
        let msg = AdbMessage::new(A_CNXN, ADB_VERSION, ADB_MAX_DATA_USB, banner.to_vec());
        let wire = msg.encode();
        let check = u32::from_le_bytes(wire[16..20].try_into().unwrap());
        assert_eq!(check, adb_checksum(banner));

        let official_banner = b"host::features=shell_v2,cmd,stat_v2,ls_v2,fixed_push_mkdir,apex,abb,fixed_push_symlink_timestamp,abb_exec,remount_shell,track_app,sendrecv_v2,sendrecv_v2_brotli,sendrecv_v2_lz4,sendrecv_v2_zstd,sendrecv_v2_dry_run_send,devicetracker_proto_format,devraw,app_info,server_status,track_mdns";
        assert_eq!(adb_checksum(official_banner), 0x701d);
    }
}
