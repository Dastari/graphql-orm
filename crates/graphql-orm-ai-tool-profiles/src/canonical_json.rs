//! Canonical JSON encoding for stable profile fingerprints.

use std::io;

use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::{Map, Value};

/// Canonically serialize a borrowed JSON tree without rebuilding its maps.
pub(crate) struct CanonicalJson<'a>(pub(crate) &'a Value);

impl Serialize for CanonicalJson<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(object) => {
                let mut entries = object.iter().collect::<Vec<_>>();
                entries.sort_unstable_by_key(|(key, _)| *key);
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, &Self(value))?;
                }
                map.end()
            }
            Value::Array(values) => serializer.collect_seq(values.iter().map(Self)),
            scalar => scalar.serialize(serializer),
        }
    }
}

struct CountingWriter(usize);

impl io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_add(buf.len())
            .ok_or_else(|| io::Error::other("serialized JSON byte count overflow"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Counts compact JSON bytes without allocating a serialized buffer.
pub(crate) fn json_byte_len<T: Serialize>(value: &T) -> Result<usize, serde_json::Error> {
    let mut writer = CountingWriter(0);
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.0)
}

/// Counts canonical JSON bytes for values without duplicate object keys.
///
/// Compact JSON byte length is invariant to object key ordering when keys are
/// distinct, so counting serialized bytes directly avoids allocating both the
/// intermediate sorted `Value` tree and the output `Vec<u8>`.
pub(crate) fn canonical_json_byte_len<T: Serialize>(value: &T) -> usize {
    json_byte_len(value).expect("fingerprint value always serializes")
}
pub(crate) fn canonical_json_bytes<T: Serialize>(value: &T) -> Vec<u8> {
    let value = serde_json::to_value(value).expect("fingerprint value always serializes");
    serde_json::to_vec(&canonical_json_value(value))
        .expect("canonical fingerprint value always serializes")
}

pub(crate) fn canonical_json_value(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries = object.into_iter().collect::<Vec<_>>();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            let mut canonical = Map::new();
            for (key, value) in entries {
                canonical.insert(key, canonical_json_value(value));
            }
            Value::Object(canonical)
        }
        Value::Array(values) => {
            Value::Array(values.into_iter().map(canonical_json_value).collect())
        }
        scalar => scalar,
    }
}

#[cfg(test)]
mod tests {
    use serde::Serialize;
    use serde_json::json;

    use super::*;

    #[derive(Serialize)]
    struct UnsortedNested {
        zeta: Vec<u32>,
        alpha: &'static str,
        nested: Inner,
    }

    #[derive(Serialize)]
    struct Inner {
        second: bool,
        first: Option<&'static str>,
    }

    #[test]
    fn canonical_json_byte_len_matches_canonical_json_bytes_len() {
        let sample = UnsortedNested {
            zeta: vec![1, 20, 300],
            alpha: "quoted \"text\"\nline",
            nested: Inner {
                second: true,
                first: Some("value"),
            },
        };
        assert_eq!(
            canonical_json_byte_len(&sample),
            canonical_json_bytes(&sample).len()
        );
        let value = json!({
            "z": [1, {"b": "x", "a": null}],
            "a": {"d": false, "c": 42}
        });
        assert_eq!(
            canonical_json_byte_len(&value),
            canonical_json_bytes(&value).len()
        );
    }
}
