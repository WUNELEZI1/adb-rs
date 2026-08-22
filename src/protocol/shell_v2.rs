//! ADB *Shell v2* protocol — service `shell,v2:<command>`.
//!
//! Shell v2 multiplexes a single stream into typed frames so the client can
//! separate `stdout` from `stderr` and learn the command's exit code — things
//! the legacy `shell:` (v1) service cannot do (v1 merges everything and gives
//! no reliable exit status). This is what Google's `adb shell` uses to report
//! `$?` and to color stderr distinctly.
//!
//! Wire format of every frame (AOSP `system/core/shell_protocol.h`):
//!
//! ```text
//! +--------+-------------------+-------------------+
//! | id: u8 | len: u32 (LE)     | payload: len bytes |
//! +--------+-------------------+-------------------+
//! ```
//!
//! `id` values follow the *current* AOSP enumeration (the one where
//! `kIdInvalid = 0` and everything is shifted up by one). Older adbd used a
//! different numbering; all devices we target (modern Android) speak the
//! current one.

/// Shell v2 frame identifier (current AOSP `shell_protocol.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ShellV2Id {
    /// Malformed / unknown frame.
    Invalid = 0,
    /// Client → device: data written to the command's stdin.
    Stdin = 1,
    /// Device → client: command stdout.
    Stdout = 2,
    /// Device → client: command stderr.
    Stderr = 3,
    /// Device → client: 4-byte LE exit code, then stream closes.
    Exit = 4,
    /// Client → device: stdin reached EOF (no more Stdin frames).
    CloseStdin = 5,
    /// Either direction: 4× u32 LE = (rows, cols, width_px, height_px).
    WindowSizeChange = 6,
}

impl TryFrom<u8> for ShellV2Id {
    type Error = ();

    fn try_from(v: u8) -> Result<Self, ()> {
        match v {
            0 => Ok(ShellV2Id::Invalid),
            1 => Ok(ShellV2Id::Stdin),
            2 => Ok(ShellV2Id::Stdout),
            3 => Ok(ShellV2Id::Stderr),
            4 => Ok(ShellV2Id::Exit),
            5 => Ok(ShellV2Id::CloseStdin),
            6 => Ok(ShellV2Id::WindowSizeChange),
            _ => Err(()),
        }
    }
}

/// Encode one Shell v2 frame.
pub fn encode_message(id: ShellV2Id, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.push(id as u8);
    v.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    v.extend_from_slice(payload);
    v
}

/// Build a `WindowSizeChange` payload (rows, cols, width_px=0, height_px=0).
pub fn window_size(rows: u16, cols: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(16);
    p.extend_from_slice(&(rows as u32).to_le_bytes());
    p.extend_from_slice(&(cols as u32).to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    p.extend_from_slice(&0u32.to_le_bytes());
    encode_message(ShellV2Id::WindowSizeChange, &p)
}

/// A decoded Shell v2 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub id: ShellV2Id,
    pub payload: Vec<u8>,
}

/// Decode one Shell v2 frame from the front of `buf`.
///
/// Returns `(frame, bytes_consumed)` when a full frame is present, or `None`
/// when more bytes are needed (or the leading byte is not a valid id, in which
/// case the caller should treat the stream as legacy/raw).
pub fn decode_frame(buf: &[u8]) -> Option<(Frame, usize)> {
    if buf.is_empty() {
        return None;
    }
    let id = match ShellV2Id::try_from(buf[0]) {
        Ok(id) => id,
        // A leading byte that is not a valid Shell v2 id means this is not a
        // v2 stream (legacy `shell:` or garbage); surface `Invalid` so the
        // caller can fall back to raw copy instead of stalling forever.
        Err(()) => return None,
    };
    if buf.len() < 5 {
        return None;
    }
    let len = u32::from_le_bytes(buf[1..5].try_into().unwrap()) as usize;
    // Defensive bound: a payload larger than this can never arrive on a shell
    // stream; treat as a desync rather than waiting for bytes that won't come.
    const MAX_SHELL_PAYLOAD: usize = 16 * 1024 * 1024;
    if len > MAX_SHELL_PAYLOAD {
        return None;
    }
    let total = 5 + len;
    if buf.len() < total {
        return None;
    }
    let payload = buf[5..total].to_vec();
    Some((Frame { id, payload }, total))
}

/// Build `shell,v2:<command>` with optional PTY parameters appended as
/// `;KEY=value` tokens (same encoding as the v1 `shell:` service).
pub fn shell_v2_service(
    command: &str,
    term: Option<&str>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> String {
    let mut s = format!("shell,v2:{command}");
    if let Some(t) = term {
        s.push_str(&format!(";TERM={t}"));
    }
    if let Some(c) = cols {
        s.push_str(&format!(";cols={c}"));
    }
    if let Some(r) = rows {
        s.push_str(&format!(";rows={r}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrip_stdout() {
        let frame = encode_message(ShellV2Id::Stdout, b"hello");
        assert_eq!(frame[0], ShellV2Id::Stdout as u8);
        assert_eq!(&frame[1..5], &5u32.to_le_bytes());
        assert_eq!(&frame[5..], b"hello");
        let (decoded, consumed) = decode_frame(&frame).unwrap();
        assert_eq!(decoded.id, ShellV2Id::Stdout);
        assert_eq!(decoded.payload, b"hello");
        assert_eq!(consumed, frame.len());
    }

    #[test]
    fn decode_exit_code() {
        let payload = 42i32.to_le_bytes();
        let frame = encode_message(ShellV2Id::Exit, &payload);
        let (decoded, _) = decode_frame(&frame).unwrap();
        assert_eq!(decoded.id, ShellV2Id::Exit);
        let code = i32::from_le_bytes(decoded.payload.try_into().unwrap());
        assert_eq!(code, 42);
    }

    #[test]
    fn decode_multiple_frames_in_one_buffer() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&encode_message(ShellV2Id::Stdout, b"ab"));
        buf.extend_from_slice(&encode_message(ShellV2Id::Stderr, b"cd"));
        buf.extend_from_slice(&encode_message(ShellV2Id::Exit, &0i32.to_le_bytes()));
        let (f1, c1) = decode_frame(&buf).unwrap();
        assert_eq!(f1, Frame { id: ShellV2Id::Stdout, payload: b"ab".to_vec() });
        let (f2, c2) = decode_frame(&buf[c1..]).unwrap();
        assert_eq!(f2, Frame { id: ShellV2Id::Stderr, payload: b"cd".to_vec() });
        let (f3, c3) = decode_frame(&buf[c1 + c2..]).unwrap();
        assert_eq!(f3.id, ShellV2Id::Exit);
        assert_eq!(c1 + c2 + c3, buf.len());
    }

    #[test]
    fn decode_incomplete_returns_none() {
        let frame = encode_message(ShellV2Id::Stdout, b"hello world");
        // Truncate the payload.
        assert!(decode_frame(&frame[..7]).is_none());
    }

    #[test]
    fn invalid_leading_byte_is_none() {
        // Byte 7 is not a valid Shell v2 id.
        assert!(decode_frame(&[7u8, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn window_size_payload_layout() {
        let msg = window_size(40, 120);
        assert_eq!(msg[0], ShellV2Id::WindowSizeChange as u8);
        let len = u32::from_le_bytes(msg[1..5].try_into().unwrap()) as usize;
        assert_eq!(len, 16);
        let body = &msg[5..];
        assert_eq!(&body[0..4], &40u32.to_le_bytes());
        assert_eq!(&body[4..8], &120u32.to_le_bytes());
        assert_eq!(&body[8..16], &[0u8; 8]);
    }
}
