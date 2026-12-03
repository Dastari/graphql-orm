//! Iterative streaming canonical JSON encoding and SHA-256 helpers.
//!
//! Preserves the legacy sorted-key `serde_json` wire format (UTF-8 key order
//! and `serde_json` scalar spelling) without cloning `Value` trees or risking
//! call-stack overflow on deeply nested JSON values. Traversal stack depth is
//! bounded by container nesting depth, independent of array or object width.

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

enum Container<'a> {
    Array {
        items: std::slice::Iter<'a, Value>,
        first: bool,
    },
    Object {
        entries: std::vec::IntoIter<(&'a str, &'a Value)>,
        first: bool,
    },
}

/// Streams compact canonical JSON (UTF-8 sorted object keys, `serde_json`
/// scalar encoding) directly into `writer` without cloning `value` or recursing.
pub(crate) fn write_canonical_json<W: Write>(value: &Value, writer: &mut W) -> io::Result<()> {
    write_canonical_json_tracked(value, writer, None)
}

fn write_canonical_json_tracked<W: Write>(
    root: &Value,
    writer: &mut W,
    mut max_stack_len: Option<&mut usize>,
) -> io::Result<()> {
    let mut stack: Vec<Container<'_>> = Vec::with_capacity(16);
    let mut current: Option<&Value> = Some(root);

    loop {
        if let Some(value) = current.take() {
            match value {
                Value::Null => writer.write_all(b"null")?,
                Value::Bool(true) => writer.write_all(b"true")?,
                Value::Bool(false) => writer.write_all(b"false")?,
                Value::Number(_) | Value::String(_) => {
                    serde_json::to_writer(&mut *writer, value)
                        .map_err(|error| io::Error::other(error.to_string()))?;
                }
                Value::Array(items) => {
                    writer.write_all(b"[")?;
                    stack.push(Container::Array {
                        items: items.iter(),
                        first: true,
                    });
                    if let Some(max_len) = max_stack_len.as_deref_mut() {
                        *max_len = (*max_len).max(stack.len());
                    }
                }
                Value::Object(map) => {
                    writer.write_all(b"{")?;
                    let mut entries: Vec<(&str, &Value)> =
                        map.iter().map(|(key, val)| (key.as_str(), val)).collect();
                    entries.sort_unstable_by_key(|(left, _)| *left);
                    stack.push(Container::Object {
                        entries: entries.into_iter(),
                        first: true,
                    });
                    if let Some(max_len) = max_stack_len.as_deref_mut() {
                        *max_len = (*max_len).max(stack.len());
                    }
                }
            }
            continue;
        }

        match stack.last_mut() {
            None => return Ok(()),
            Some(Container::Array { items, first }) => {
                if let Some(next_item) = items.next() {
                    if *first {
                        *first = false;
                    } else {
                        writer.write_all(b",")?;
                    }
                    current = Some(next_item);
                } else {
                    writer.write_all(b"]")?;
                    stack.pop();
                }
            }
            Some(Container::Object { entries, first }) => {
                if let Some((key, next_val)) = entries.next() {
                    if *first {
                        *first = false;
                    } else {
                        writer.write_all(b",")?;
                    }
                    serde_json::to_writer(&mut *writer, key)
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    writer.write_all(b":")?;
                    current = Some(next_val);
                } else {
                    writer.write_all(b"}")?;
                    stack.pop();
                }
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_and_deep_values_keep_canonical_stack_bounded_by_depth() {
        const WIDE_LEN: usize = 1_000_000;
        let wide_array = Value::Array(vec![Value::from(0); WIDE_LEN]);
        let mut expected = Vec::with_capacity(WIDE_LEN * 2 + 1);
        expected.push(b'[');
        for index in 0..WIDE_LEN {
            if index > 0 {
                expected.push(b',');
            }
            expected.push(b'0');
        }
        expected.push(b']');
        let expected_hash = hex_sha256(&expected);

        let mut bytes = Vec::with_capacity(expected.len());
        let mut max_stack = 0;
        write_canonical_json_tracked(&wide_array, &mut bytes, Some(&mut max_stack)).unwrap();
        assert_eq!(max_stack, 1);
        assert_eq!(bytes, expected);
        assert_eq!(canonical_json_hash(&wide_array), expected_hash);

        let mut deep = Value::Null;
        for _ in 0..512_usize {
            deep = Value::Array(vec![deep]);
        }
        let mut deep_bytes = Vec::new();
        let mut deep_max_stack = 0;
        write_canonical_json_tracked(&deep, &mut deep_bytes, Some(&mut deep_max_stack)).unwrap();
        assert_eq!(deep_max_stack, 512);
        assert_eq!(
            deep_bytes,
            format!("{}null{}", "[".repeat(512), "]".repeat(512)).into_bytes()
        );
    }
}
