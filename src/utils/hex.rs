//! Hexadecimal encode/decode helpers (thin wrappers over the `hex` crate).

use anyhow::Result;

/// Encode bytes as a lowercase hex string.
pub fn encode(bytes: &[u8]) -> String {
    hex::encode(bytes)
}

/// Decode a hex string into bytes.
pub fn decode(s: &str) -> Result<Vec<u8>> {
    Ok(hex::decode(s)?)
}
