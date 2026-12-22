//! ADB transport framing: message constants, [`AdbMessage`] encoding and the
//! decoder that validates magic and (for legacy peers) the byte-sum checksum.

/// Earliest ADB protocol version: `data_check` is computed (byte sum) and verified by the receiver.
pub const A_VERSION_MIN: u32 = 0x0100_0000;
/// From this version on, `data_check` is neither computed nor verified (AOSP `A_VERSION_SKIP_CHECKSUM`).
///
/// Android 11 (API 30) adbd advertises it: in its CNXN/AUTH/OPEN frames
/// `data_check` holds an arbitrary value; official adb likewise writes anything and ignores the field.
/// Verifying it under the old rules would mark every valid frame as corrupt. Older releases (API 21/27)
/// still use `A_VERSION_MIN` with byte-sum verification, so the correct [`crate::utils::adb_checksum`] is required.
pub const A_VERSION_SKIP_CHECKSUM: u32 = 0x0100_0001;
/// Protocol version we advertise (matches current AOSP adb).
pub const ADB_VERSION: u32 = A_VERSION_SKIP_CHECKSUM;
/// Maximum payload size negotiated for TCP transports.
pub const ADB_MAX_DATA_TCP: u32 = 1024 * 1024;
/// Maximum payload size for USB transports.
///
/// Matches AOSP `MAX_PAYLOAD_USB` (256 KiB). Older adbd advertise their own
/// (smaller) value in the CNXN reply; we obey the negotiated minimum on
/// outbound writes and stream-parse inbound data, so a larger value is safe
/// and gives higher throughput on modern devices.
pub const ADB_MAX_DATA_USB: u32 = 256 * 1024;

// ADB transport command identifiers ("CNXN", "AUTH", ... as little-endian u32).
pub const A_SYNC: u32 = 0x434e_5953;
pub const A_CNXN: u32 = 0x4e58_4e43;
/// `STLS`: request/acknowledge a TLS 1.3 upgrade on this transport (Android 11+ wireless debugging).
pub const A_STLS: u32 = 0x534c_5453;
/// TLS upgrade protocol version (`A_STLS_VERSION`, AOSP adb.h).
pub const A_STLS_VERSION: u32 = 0x0100_0000;
pub const A_AUTH: u32 = 0x4854_5541;
pub const A_OPEN: u32 = 0x4e45_504f;
pub const A_OKAY: u32 = 0x5941_4b4f;
pub const A_CLSE: u32 = 0x4553_4c43;
pub const A_WRTE: u32 = 0x4554_5257;

// AUTH sub-commands.
pub const ADB_AUTH_TOKEN: u32 = 1;
pub const ADB_AUTH_SIGNATURE: u32 = 2;
pub const ADB_AUTH_RSAPUBLICKEY: u32 = 3;

/// A single ADB transport message.
#[derive(Debug, Clone)]
pub struct AdbMessage {
    pub command: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub data: Vec<u8>,
}

impl AdbMessage {
    pub fn new(command: u32, arg0: u32, arg1: u32, data: Vec<u8>) -> Self {
        Self {
            command,
            arg0,
            arg1,
            data,
        }
    }

    /// Serialize a message with its 24-byte little-endian header.
    pub fn encode(&self) -> Vec<u8> {
        Self::encode_parts(self.command, self.arg0, self.arg1, &self.data)
    }

    /// Serialize straight from a payload slice.
    ///
    /// The hot write path already owns its payload, so building an `AdbMessage`
    /// first would copy the whole chunk (up to `maxdata`, 64 KiB by default) a
    /// second time just to have something to serialize.
    pub fn encode_parts(command: u32, arg0: u32, arg1: u32, data: &[u8]) -> Vec<u8> {
        crate::trace!(
            "-> {} arg0={} arg1={} len={}",
            cmd_name(command),
            arg0,
            arg1,
            data.len()
        );
        let magic = command ^ 0xffff_ffff;
        let mut v = Vec::with_capacity(24 + data.len());
        v.extend_from_slice(&command.to_le_bytes());
        v.extend_from_slice(&arg0.to_le_bytes());
        v.extend_from_slice(&arg1.to_le_bytes());
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(&crate::utils::adb_checksum(data).to_le_bytes());
        v.extend_from_slice(&magic.to_le_bytes());
        v.extend_from_slice(data);
        v
    }
}

/// Human-readable name for a transport command (debug logging).
#[allow(dead_code)]
pub(super) fn cmd_name(c: u32) -> &'static str {
    match c {
        A_SYNC => "A_SYNC",
        A_CNXN => "A_CNXN",
        A_STLS => "A_STLS",
        A_AUTH => "A_AUTH",
        A_OPEN => "A_OPEN",
        A_OKAY => "A_OKAY",
        A_CLSE => "A_CLSE",
        A_WRTE => "A_WRTE",
        _ => "UNKNOWN",
    }
}

/// Outcome of attempting to decode one ADB message from a byte buffer.
pub enum DecodeOutcome {
    /// Not enough bytes for a full frame yet; wait for more.
    Incomplete,
    /// A frame was present but failed magic/CRC validation — the stream is
    /// desynchronised or corrupt and the connection must be torn down.
    Invalid,
    /// One message decoded successfully (`message`, `bytes_consumed`).
    Ok(AdbMessage, usize),
}

/// Try to decode one message from `buf`.
///
/// Beyond framing, this validates the two integrity fields the AOSP wire
/// protocol requires every recipient to check (`protocol.txt`: "Receipt of an
/// invalid message header, corrupt message payload ... MUST result in the
/// closing of the remote connection"):
///   * `magic` must equal `command ^ 0xffffffff` (otherwise we are not aligned
///     on a real frame boundary), and
///   * `data_check` must equal the AOSP checksum (byte sum) of the payload.
pub fn decode_message(buf: &[u8]) -> DecodeOutcome {
    decode_message_ex(buf, true)
}

/// Same as [`decode_message`], but can skip `data_crc32` verification based on the negotiated version.
///
/// `verify_crc` should be `peer version < [`A_VERSION_SKIP_CHECKSUM`]`:
/// the field is meaningless in newer protocols and verifying it would drop valid frames.
pub fn decode_message_ex(buf: &[u8], verify_checksum: bool) -> DecodeOutcome {
    if buf.len() < 24 {
        return DecodeOutcome::Incomplete;
    }
    let command = u32::from_le_bytes(buf[0..4].try_into().unwrap());
    let arg0 = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let arg1 = u32::from_le_bytes(buf[8..12].try_into().unwrap());
    let data_len = u32::from_le_bytes(buf[12..16].try_into().unwrap()) as usize;
    let crc_stored = u32::from_le_bytes(buf[16..20].try_into().unwrap());
    let magic = u32::from_le_bytes(buf[20..24].try_into().unwrap());
    if magic != command ^ 0xffff_ffff {
        return DecodeOutcome::Invalid;
    }
    // Defensive bound: a frame whose declared data length is absurd can never
    // be completed (the bytes will never arrive), and would otherwise leave the
    // caller stuck in `Incomplete` forever — the actor's run loop has no recv
    // timeout, so a misaligned stream would silently wedge the connection.
    // Treat such a frame as corrupt/misaligned rather than waiting endlessly.
    const MAX_ADB_DATA: usize = 4 * 1024 * 1024;
    if data_len > MAX_ADB_DATA {
        return DecodeOutcome::Invalid;
    }
    let total = 24 + data_len;
    if buf.len() < total {
        return DecodeOutcome::Incomplete;
    }
    let data = buf[24..total].to_vec();
    if verify_checksum && crc_stored != crate::utils::adb_checksum(&data) {
        return DecodeOutcome::Invalid;
    }
    DecodeOutcome::Ok(
        AdbMessage {
            command,
            arg0,
            arg1,
            data,
        },
        total,
    )
}

// ---------------------------------------------------------------------------
// Actor

pub(super) fn hex_dump(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 3);
    for (i, byte) in b.iter().enumerate() {
        if i > 0 && i % 16 == 0 {
            s.push(' ');
        }
        s.push_str(&format!("{byte:02x}"));
        if i % 2 == 1 {
            s.push(' ');
        }
    }
    s.trim_end().to_string()
}
