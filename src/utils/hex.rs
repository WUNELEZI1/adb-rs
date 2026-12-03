//! Hexadecimal encode/decode helpers (self-implemented, no `hex` crate).

use crate::error::Result;

const LUT: &[u8; 16] = b"0123456789abcdef";

/// Encode bytes as a lowercase hex string.
pub fn encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(LUT[(b >> 4) as usize] as char);
        s.push(LUT[(b & 0x0f) as usize] as char);
    }
    s
}

/// Decode a hex string into bytes.
pub fn decode(s: &str) -> Result<Vec<u8>> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        crate::bail!("odd-length hex string ({} chars)", bytes.len());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(c: u8) -> Result<u8> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => crate::bail!("invalid hex digit: {:?}", c as char),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let data = [0x00u8, 0x0f, 0xa5, 0xff, 0x10];
        let s = encode(&data);
        assert_eq!(s, "000fa5ff10");
        assert_eq!(decode(&s).unwrap(), data);
    }

    #[test]
    fn uppercase_and_empty() {
        assert_eq!(decode("DEADBEEF").unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);
        assert!(decode("").unwrap().is_empty());
    }

    #[test]
    fn rejects_invalid() {
        assert!(decode("abc").is_err()); // odd length
        assert!(decode("zz").is_err()); // non-hex
    }
}
