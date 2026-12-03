//! Iterative streaming canonical JSON encoding and SHA-256 helpers.
//!
//! Preserves the legacy sorted-key `serde_json` wire format (UTF-8 key order
//! and `serde_json` scalar spelling) without cloning `Value` trees or risking
//! call-stack overflow on deeply nested JSON values.

use std::io::{self, Write};

use serde_json::Value;
use sha2::{Digest, Sha256};

pub(crate) struct Sha256Writer(Sha256);

impl Sha256Writer {
    pub(crate) fn new() -> Self {
        Self(Sha256::new())
    }

    pub(crate) fn finish_hex(self) -> String {
        format!("{:x}", self.0.finalize())
    }
}

impl Write for Sha256Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

enum Frame<'a> {
    Value(&'a Value),
    Byte(u8),
    ObjectKey(&'a str),
}

/// Streams compact canonical JSON (UTF-8 sorted object keys, `serde_json`
/// scalar encoding) directly into `writer` without cloning `value` or recursing.
pub(crate) fn write_canonical_json<W: Write>(value: &Value, writer: &mut W) -> io::Result<()> {
    let mut stack = Vec::with_capacity(16);
    stack.push(Frame::Value(value));

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Byte(byte) => writer.write_all(&[byte])?,
            Frame::ObjectKey(key) => {
                serde_json::to_writer(&mut *writer, key)
                    .map_err(|error| io::Error::other(error.to_string()))?;
                writer.write_all(b":")?;
            }
            Frame::Value(current) => match current {
                Value::Null => writer.write_all(b"null")?,
                Value::Bool(true) => writer.write_all(b"true")?,
                Value::Bool(false) => writer.write_all(b"false")?,
                Value::Number(_) | Value::String(_) => {
                    serde_json::to_writer(&mut *writer, current)
                        .map_err(|error| io::Error::other(error.to_string()))?;
                }
                Value::Array(items) => {
                    writer.write_all(b"[")?;
                    stack.push(Frame::Byte(b']'));
                    for (index, item) in items.iter().enumerate().rev() {
                        stack.push(Frame::Value(item));
                        if index > 0 {
                            stack.push(Frame::Byte(b','));
                        }
                    }
                }
                Value::Object(map) => {
                    writer.write_all(b"{")?;
                    stack.push(Frame::Byte(b'}'));
                    let mut entries: Vec<(&str, &Value)> =
                        map.iter().map(|(key, val)| (key.as_str(), val)).collect();
                    entries.sort_unstable_by_key(|(left, _)| *left);
                    for (index, (key, val)) in entries.into_iter().enumerate().rev() {
                        stack.push(Frame::Value(val));
                        stack.push(Frame::ObjectKey(key));
                        if index > 0 {
                            stack.push(Frame::Byte(b','));
                        }
                    }
                }
            },
        }
    }
    Ok(())
}

/// Encodes `value` as compact UTF-8-key-sorted canonical JSON bytes.
pub(crate) fn canonical_json_bytes(value: &Value) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_canonical_json(value, &mut bytes).expect("canonical semantic JSON serializes");
    bytes
}

/// Computes the lowercase hexadecimal SHA-256 of compact UTF-8-key-sorted
/// canonical JSON without allocating an intermediate byte buffer.
pub(crate) fn canonical_json_hash(value: &Value) -> String {
    let mut writer = Sha256Writer::new();
    write_canonical_json(value, &mut writer).expect("JSON value serializes");
    writer.finish_hex()
}

/// Returns the lowercase hexadecimal SHA-256 of `bytes`.
pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
