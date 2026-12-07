//! ADB Shell v2 (`shell,v2[,OPTIONS]:<command>`) framing.
//!
//! Every frame is a one-byte id, a four-byte little-endian payload length and
//! the payload. The numeric ids below are the stable AOSP `ShellProtocol::Id`
//! values; there is no shifted "current" numbering.

/// Shell v2 frame identifier (AOSP `shell_protocol.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ShellV2Id {
    Stdin = 0,
    Stdout = 1,
    Stderr = 2,
    Exit = 3,
    CloseStdin = 4,
    WindowSizeChange = 5,
    Invalid = 255,
}

impl TryFrom<u8> for ShellV2Id {
    type Error = ();

    fn try_from(v: u8) -> Result<Self, ()> {
        match v {
            0 => Ok(Self::Stdin),
            1 => Ok(Self::Stdout),
            2 => Ok(Self::Stderr),
            3 => Ok(Self::Exit),
            4 => Ok(Self::CloseStdin),
            5 => Ok(Self::WindowSizeChange),
            255 => Ok(Self::Invalid),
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

/// Build the ASCII, NUL-terminated winsize payload used by AOSP:
/// `<rows>x<cols>,<width_px>x<height_px>\0`.
pub fn window_size(rows: u16, cols: u16) -> Vec<u8> {
    encode_message(
        ShellV2Id::WindowSizeChange,
        format!("{rows}x{cols},0x0\0").as_bytes(),
    )
}

/// A decoded Shell v2 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub id: ShellV2Id,
    pub payload: Vec<u8>,
}

/// Decode one complete frame from the front of `buf`.
///
/// `None` means that more bytes are needed, or that the id/length is invalid.
pub fn decode_frame(buf: &[u8]) -> Option<(Frame, usize)> {
    if buf.len() < 5 {
        return None;
    }
    let id = ShellV2Id::try_from(buf[0]).ok()?;
    if id == ShellV2Id::Invalid {
        return None;
    }
    let len = u32::from_le_bytes(buf[1..5].try_into().ok()?) as usize;
    const MAX_SHELL_PAYLOAD: usize = 16 * 1024 * 1024;
    if len > MAX_SHELL_PAYLOAD {
        return None;
    }
    let total = 5usize.checked_add(len)?;
    if buf.len() < total {
        return None;
    }
    Some((
        Frame {
            id,
            payload: buf[5..total].to_vec(),
        },
        total,
    ))
}

/// Read a stream of Shell v2 frames from `rd`, invoking `on_frame` for each
/// complete frame until the stream closes or errors.
///
/// This centralises the "accumulate bytes → drain complete frames" loop shared
/// by interactive `shell` and the capture helpers, so framing bugs are fixed
/// in one place. That is the only AOSP-sanctioned way to demux the v2 stream.
pub fn read_frames<R: std::io::Read>(
    rd: &mut R,
    mut on_frame: impl FnMut(Frame),
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = match rd.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        buf.extend_from_slice(&chunk[..n]);
        while let Some((frame, used)) = decode_frame(&buf) {
            buf.drain(..used);
            on_frame(frame);
        }
    }
    Ok(())
}

/// Build `shell,v2[,pty][,TERM=...][,cols=...][,rows=...]:<command>`.
/// Options belong before the colon; putting them after the command changes the
/// command executed by the remote shell instead of configuring the service.
pub fn shell_v2_service(
    command: &str,
    term: Option<&str>,
    cols: Option<u16>,
    rows: Option<u16>,
    pty: bool,
) -> String {
    let mut s = String::from("shell,v2");
    if pty {
        s.push_str(",pty");
    }
    if let Some(t) = term {
        s.push_str(&format!(",TERM={t}"));
    }
    if let Some(c) = cols {
        s.push_str(&format!(",cols={c}"));
    }
    if let Some(r) = rows {
        s.push_str(&format!(",rows={r}"));
    }
    s.push(':');
    s.push_str(command);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_aosp() {
        assert_eq!(ShellV2Id::Stdin as u8, 0);
        assert_eq!(ShellV2Id::Stdout as u8, 1);
        assert_eq!(ShellV2Id::Stderr as u8, 2);
        assert_eq!(ShellV2Id::Exit as u8, 3);
        assert_eq!(ShellV2Id::CloseStdin as u8, 4);
        assert_eq!(ShellV2Id::WindowSizeChange as u8, 5);
        assert_eq!(ShellV2Id::Invalid as u8, 255);
    }

    #[test]
    fn encode_decode_roundtrip_stdout() {
        let frame = encode_message(ShellV2Id::Stdout, b"hello");
        assert_eq!(frame[0], 1);
        assert_eq!(&frame[1..5], &5u32.to_le_bytes());
        let (decoded, consumed) = decode_frame(&frame).unwrap();
        assert_eq!(decoded.id, ShellV2Id::Stdout);
        assert_eq!(decoded.payload, b"hello");
        assert_eq!(consumed, frame.len());
    }

    #[test]
    fn exit_payload_is_one_byte() {
        let frame = encode_message(ShellV2Id::Exit, &[42]);
        assert_eq!(frame.len(), 6);
        let (decoded, _) = decode_frame(&frame).unwrap();
        assert_eq!(decoded.id, ShellV2Id::Exit);
        assert_eq!(decoded.payload, vec![42]);
    }

    #[test]
    fn decode_multiple_frames_in_one_buffer() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&encode_message(ShellV2Id::Stdout, b"ab"));
        buf.extend_from_slice(&encode_message(ShellV2Id::Stderr, b"cd"));
        buf.extend_from_slice(&encode_message(ShellV2Id::Exit, &[0]));
        let (f1, c1) = decode_frame(&buf).unwrap();
        assert_eq!(f1.id, ShellV2Id::Stdout);
        let (f2, c2) = decode_frame(&buf[c1..]).unwrap();
        assert_eq!(f2.id, ShellV2Id::Stderr);
        let (f3, c3) = decode_frame(&buf[c1 + c2..]).unwrap();
        assert_eq!(f3.id, ShellV2Id::Exit);
        assert_eq!(c1 + c2 + c3, buf.len());
    }

    #[test]
    fn read_frames_handles_split_and_batched_frames() {
        // Frames split across reads and batched in one read must demux identically.
        let mut wire = Vec::new();
        wire.extend_from_slice(&encode_message(ShellV2Id::Stdout, b"hel"));
        wire.extend_from_slice(&encode_message(ShellV2Id::Exit, &[7]));
        let expected = vec![
            (ShellV2Id::Stdout, b"hel".to_vec()),
            (ShellV2Id::Exit, vec![7]),
        ];

        // Batched: whole stream delivered in one read.
        let mut got = Vec::new();
        read_frames(&mut wire.as_slice(), |f| got.push((f.id, f.payload))).unwrap();
        assert_eq!(got, expected);

        // Split: one byte per read forces partial-frame accumulation.
        struct OneByte<'a>(&'a [u8]);
        impl std::io::Read for OneByte<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.0.is_empty() || buf.is_empty() {
                    return Ok(0);
                }
                buf[0] = self.0[0];
                self.0 = &self.0[1..];
                Ok(1)
            }
        }
        let mut got = Vec::new();
        read_frames(&mut OneByte(&wire), |f| got.push((f.id, f.payload))).unwrap();
        assert_eq!(got, expected);
    }

    #[test]
    fn decode_incomplete_or_invalid_returns_none() {
        let frame = encode_message(ShellV2Id::Stdout, b"hello world");
        assert!(decode_frame(&frame[..7]).is_none());
        assert!(decode_frame(&[7, 0, 0, 0, 0]).is_none());
        assert!(decode_frame(&[255, 0, 0, 0, 0]).is_none());
    }

    #[test]
    fn window_size_matches_aosp_ascii_layout() {
        let msg = window_size(40, 120);
        assert_eq!(msg[0], ShellV2Id::WindowSizeChange as u8);
        assert_eq!(&msg[5..], b"40x120,0x0\0");
        let len = u32::from_le_bytes(msg[1..5].try_into().unwrap()) as usize;
        assert_eq!(len, msg.len() - 5);
    }

    #[test]
    fn service_options_precede_command() {
        assert_eq!(
            shell_v2_service("echo hi; pwd", Some("xterm"), Some(120), Some(40), false),
            "shell,v2,TERM=xterm,cols=120,rows=40:echo hi; pwd"
        );
        assert_eq!(shell_v2_service("", None, None, None, false), "shell,v2:");
    }
}
