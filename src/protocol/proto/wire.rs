//! Minimal protobuf wire-format primitives (varint, length-delimited fields).
//!
//! AOSP adb speaks protobuf for `host:server-status`, `track-app` and
//! `track-devices-proto-*`. Pulling in `prost` would add a proc-macro build
//! dependency to a crate that deliberately ships with only crypto crates, so
//! the handful of messages are encoded/decoded by hand here.

use crate::error::Result;

pub const WIRE_VARINT: u8 = 0;
pub const WIRE_LEN: u8 = 2;

/// Append a base-128 varint.
pub fn put_varint(buf: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            buf.push(byte);
            return;
        }
        buf.push(byte | 0x80);
    }
}

/// Append a field key (field number + wire type).
pub fn put_key(buf: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(buf, (u64::from(field) << 3) | u64::from(wire));
}

/// Append a varint-typed field.
pub fn put_uint(buf: &mut Vec<u8>, field: u32, v: u64) {
    put_key(buf, field, WIRE_VARINT);
    put_varint(buf, v);
}

/// Append a bool field (only when true, matching proto3 default omission).
pub fn put_bool(buf: &mut Vec<u8>, field: u32, v: bool) {
    if v {
        put_uint(buf, field, 1);
    }
}

/// Append an optional bool field; `Some(false)` is still emitted explicitly.
pub fn put_opt_bool(buf: &mut Vec<u8>, field: u32, v: Option<bool>) {
    if let Some(b) = v {
        put_uint(buf, field, u64::from(b));
    }
}

/// Append an optional signed 64-bit field.
pub fn put_opt_int(buf: &mut Vec<u8>, field: u32, v: Option<i64>) {
    if let Some(n) = v {
        put_uint(buf, field, n as u64);
    }
}

/// Append a length-delimited field.
pub fn put_bytes(buf: &mut Vec<u8>, field: u32, data: &[u8]) {
    put_key(buf, field, WIRE_LEN);
    put_varint(buf, data.len() as u64);
    buf.extend_from_slice(data);
}

/// Append a string field (proto3 omits empty strings).
pub fn put_str(buf: &mut Vec<u8>, field: u32, s: &str) {
    if !s.is_empty() {
        put_bytes(buf, field, s.as_bytes());
    }
}

/// Append an optional string field (an explicit empty string is still emitted).
pub fn put_opt_str(buf: &mut Vec<u8>, field: u32, s: Option<&str>) {
    if let Some(v) = s {
        put_bytes(buf, field, v.as_bytes());
    }
}

/// Cursor over a encoded protobuf message.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

/// One decoded field: number, wire type and (for length-delimited) payload.
pub enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Skipped,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    fn varint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        let mut shift = 0u32;
        loop {
            if self.pos >= self.buf.len() {
                crate::bail!("protobuf: truncated varint");
            }
            let b = self.buf[self.pos];
            self.pos += 1;
            if shift >= 64 {
                crate::bail!("protobuf: varint too long");
            }
            out |= u64::from(b & 0x7f) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
    }

    fn len_bytes(&mut self) -> Result<&'a [u8]> {
        let len = self.varint()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| crate::anyhow!("protobuf: length overflow"))?;
        if end > self.buf.len() {
            crate::bail!("protobuf: truncated length-delimited field");
        }
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    /// Read the next field. Returns `None` at end of message.
    pub fn next_field(&mut self) -> Result<Option<(u32, Value<'a>)>> {
        if self.is_empty() {
            return Ok(None);
        }
        let key = self.varint()?;
        let field = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let value = match wire {
            WIRE_VARINT => Value::Varint(self.varint()?),
            WIRE_LEN => Value::Bytes(self.len_bytes()?),
            1 => {
                // fixed64
                if self.pos + 8 > self.buf.len() {
                    crate::bail!("protobuf: truncated fixed64");
                }
                self.pos += 8;
                Value::Skipped
            }
            5 => {
                // fixed32
                if self.pos + 4 > self.buf.len() {
                    crate::bail!("protobuf: truncated fixed32");
                }
                self.pos += 4;
                Value::Skipped
            }
            other => crate::bail!("protobuf: unsupported wire type {other}"),
        };
        Ok(Some((field, value)))
    }
}

/// Decode a length-delimited field as UTF-8 (lossy to stay forwards compatible).
pub fn as_str(data: &[u8]) -> String {
    String::from_utf8_lossy(data).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip() {
        let mut buf = Vec::new();
        put_varint(&mut buf, 300);
        let mut r = Reader::new(&buf);
        assert_eq!(r.varint().unwrap(), 300);
    }

    #[test]
    fn fields_skip_and_read() {
        let mut buf = Vec::new();
        put_uint(&mut buf, 1, 7);
        put_str(&mut buf, 2, "abc");
        let mut r = Reader::new(&buf);
        assert!(matches!(
            r.next_field().unwrap(),
            Some((1, Value::Varint(7)))
        ));
        match r.next_field().unwrap() {
            Some((2, Value::Bytes(b))) => assert_eq!(b, b"abc"),
            _ => panic!("expected bytes field"),
        }
        assert!(r.next_field().unwrap().is_none());
    }
}
