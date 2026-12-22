//! Shared ACP wire limits, strict duplicate-key rejecting JSON parsing,
//! literal non-command prompt framing, and bounded frame accounting.

#[cfg(feature = "provider-antigravity-acp")]
use std::fmt;

#[cfg(feature = "provider-antigravity-acp")]
use serde::de::{DeserializeSeed, Deserializer, Error as _, MapAccess, SeqAccess, Visitor};
#[cfg(feature = "provider-antigravity-acp")]
use serde_json::Number;
use serde_json::{Map, Value, json};

#[cfg(feature = "provider-antigravity-acp")]
use super::transport::AcpWireTransport;
use crate::{AiProviderFailureCategory as Failure, ProviderError};

/// Maximum single ACP wire frame size (16 MiB).
pub(in crate::providers) const ACP_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Maximum cumulative ACP wire bytes per run/process (64 MiB).
pub(in crate::providers) const ACP_MAX_TOTAL_WIRE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum ACP wire frames per run/process.
pub(in crate::providers) const ACP_MAX_FRAMES: usize = 65_536;
/// Maximum JSON nesting depth accepted by the strict parser.
#[cfg(feature = "provider-antigravity-acp")]
const ACP_MAX_JSON_DEPTH: usize = 64;

pub(in crate::providers) fn classified(category: Failure) -> ProviderError {
    ProviderError::Classified(category)
}

pub(in crate::providers) fn classify_protocol(
    error: ProviderError,
    category: Failure,
) -> ProviderError {
    if error.safe_category() == Failure::ProtocolViolation {
        classified(category)
    } else {
        error
    }
}

pub(in crate::providers) fn rejected() -> ProviderError {
    ProviderError::Classified(Failure::ProtocolViolation)
}

/// Whether `object` holds every key in `keys` and no other.
pub(in crate::providers) fn has_exact_keys(object: &Map<String, Value>, keys: &[&str]) -> bool {
    object.len() == keys.len() && keys.iter().all(|key| object.contains_key(*key))
}

/// Returns the update of a session notification that holds exactly the update
/// fields in `keys`, in an envelope for `session` that adds nothing.
///
/// Reports of a session's settings use this rule instead of
/// `harness_tolerance`: a name that is not a known word there would pass as
/// informational, and in a settings report every field is a setting. The
/// caller compares the values.
pub(in crate::providers) fn exact_session_update<'a>(
    message: &'a Value,
    session: &str,
    keys: &[&str],
) -> Option<&'a Map<String, Value>> {
    let envelope = message.as_object()?;
    let params = envelope.get("params")?.as_object()?;
    let update = params.get("update")?.as_object()?;
    (has_exact_keys(envelope, &["jsonrpc", "method", "params"])
        && envelope["jsonrpc"] == "2.0"
        && has_exact_keys(params, &["sessionId", "update"])
        && params["sessionId"] == session
        && has_exact_keys(update, keys))
    .then_some(update)
}

/// Validates a bounded, non-empty, control-free ACP identifier (session ID,
/// string RPC ID, or tool-call ID).
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) fn is_valid_acp_id(value: &str) -> bool {
    !value.is_empty() && value.len() <= 200 && !value.chars().any(char::is_control)
}

/// Validates a JSON-RPC 2.0 `id` field: only non-negative integer or bounded
/// control-free string IDs are accepted; `null`, booleans, floats, arrays, and
/// objects are rejected.
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) fn is_valid_rpc_id(value: &Value) -> bool {
    value.as_u64().is_some() || value.as_str().is_some_and(is_valid_acp_id)
}

/// Reversible non-command literal prompt envelope.
///
/// Escapes every `@` to `\u0040` and wraps each text block in a JSON string
/// preceded by an ordinary non-slash prefix so neither leading `/command`
/// parsers nor `@path` reference expanders can activate native harness
/// commands or implicit file references.
pub(in crate::providers) fn encode_literal_prompt(
    input: Vec<String>,
    maximum_bytes: u64,
) -> Result<Vec<Value>, ProviderError> {
    const PREFIX: &str = "Message content as a JSON string; decode it as ordinary text:\n";
    if input.is_empty() {
        return Err(ProviderError::InvalidRequest);
    }
    let mut bytes = 0u64;
    input
        .into_iter()
        .map(|text| {
            let encoded = serde_json::to_string(&text)
                .map_err(|_| rejected())?
                .replace('@', "\\u0040");
            let literal = format!("{PREFIX}{encoded}");
            bytes = bytes
                .checked_add(literal.len() as u64)
                .ok_or_else(rejected)?;
            if bytes > maximum_bytes {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({"type": "text", "text": literal}))
        })
        .collect()
}

/// Depth-bounded strict JSON parser that rejects duplicate keys in any object
/// and rejects trailing non-whitespace bytes.
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) fn parse_strict_json_slice(bytes: &[u8]) -> Result<Value, ProviderError> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value = StrictValueSeed { depth: 0 }
        .deserialize(&mut deserializer)
        .map_err(|_| rejected())?;
    deserializer.end().map_err(|_| rejected())?;
    Ok(value)
}

#[cfg(feature = "provider-antigravity-acp")]
struct StrictValueSeed {
    depth: usize,
}

#[cfg(feature = "provider-antigravity-acp")]
impl<'de> DeserializeSeed<'de> for StrictValueSeed {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        if self.depth > ACP_MAX_JSON_DEPTH {
            return Err(D::Error::custom("json depth exceeded"));
        }
        deserializer.deserialize_any(StrictValueVisitor { depth: self.depth })
    }
}

#[cfg(feature = "provider-antigravity-acp")]
struct StrictValueVisitor {
    depth: usize,
}

#[cfg(feature = "provider-antigravity-acp")]
impl<'de> Visitor<'de> for StrictValueVisitor {
    type Value = Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("any valid JSON value without duplicate object keys")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Value::Number(Number::from(value)))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
    where
        E: serde::de::Error,
    {
        Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| E::custom("non-finite json number"))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
        Ok(Value::String(value))
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
    where
        A: SeqAccess<'de>,
    {
        let mut values = Vec::new();
        while let Some(elem) = seq.next_element_seed(StrictValueSeed {
            depth: self.depth + 1,
        })? {
            values.push(elem);
        }
        Ok(Value::Array(values))
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut object = Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if object.contains_key(&key) {
                return Err(A::Error::custom("duplicate json object key"));
            }
            let value = map.next_value_seed(StrictValueSeed {
                depth: self.depth + 1,
            })?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    }
}

/// Per-process bounded wire counters and monotonically increasing JSON-RPC IDs.
#[cfg(feature = "provider-antigravity-acp")]
#[derive(Default)]
pub(in crate::providers) struct AcpWireCounters {
    pub(in crate::providers) bytes: usize,
    pub(in crate::providers) frames: usize,
    pub(in crate::providers) serial: u64,
}

#[cfg(feature = "provider-antigravity-acp")]
impl AcpWireCounters {
    pub(in crate::providers) fn next_id(&mut self) -> Result<u64, ProviderError> {
        self.serial = self.serial.checked_add(1).ok_or_else(rejected)?;
        Ok(self.serial)
    }

    /// Reads one newline-terminated JSON-RPC 2.0 frame, enforcing frame,
    /// cumulative-wire, and frame-count caps before accepting it, rejecting
    /// duplicate JSON object keys and `id: null` tricks.
    pub(in crate::providers) async fn read_strict_rpc_frame(
        &mut self,
        transport: &dyn AcpWireTransport,
    ) -> Result<(Vec<u8>, Value), ProviderError> {
        let bytes = transport.read_frame().await?;
        self.bytes = self
            .bytes
            .checked_add(bytes.len())
            .ok_or_else(|| classified(Failure::ProtocolFrameLimit))?;
        self.frames = self
            .frames
            .checked_add(1)
            .ok_or_else(|| classified(Failure::ProtocolFrameLimit))?;
        if bytes.len() > ACP_MAX_FRAME_BYTES
            || self.bytes > ACP_MAX_TOTAL_WIRE_BYTES
            || self.frames > ACP_MAX_FRAMES
        {
            return Err(classified(Failure::ProtocolFrameLimit));
        }
        if !bytes.ends_with(b"\n") {
            return Err(rejected());
        }
        let value = parse_strict_json_slice(&bytes)?;
        let Some(object) = value.as_object() else {
            return Err(rejected());
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(rejected());
        }
        // Reject explicit `"id": null` tricks on requests, responses, or notifications.
        if let Some(id) = object.get("id")
            && !is_valid_rpc_id(id)
        {
            return Err(rejected());
        }
        Ok((bytes, value))
    }
}

/// Serializes and writes one bounded newline-terminated JSON-RPC frame.
#[cfg(feature = "provider-antigravity-acp")]
pub(in crate::providers) async fn send_json_frame(
    transport: &dyn AcpWireTransport,
    value: &Value,
) -> Result<(), ProviderError> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| rejected())?;
    bytes.push(b'\n');
    if bytes.len() > ACP_MAX_FRAME_BYTES {
        return Err(classified(Failure::ProtocolFrameLimit));
    }
    transport.write_frame(bytes).await
}

#[cfg(all(test, feature = "provider-antigravity-acp"))]
mod tests {
    use super::*;

    #[test]
    fn strict_json_parser_rejects_duplicate_keys_at_any_depth() {
        assert!(parse_strict_json_slice(br#"{"a":1,"b":2}"#).is_ok());
        assert!(parse_strict_json_slice(br#"{"a":1,"a":2}"#).is_err());
        assert!(parse_strict_json_slice(br#"{"outer":{"x":1,"x":2}}"#).is_err());
        assert!(parse_strict_json_slice(br#"{"arr":[{"k":1,"k":2}]}"#).is_err());
        assert!(parse_strict_json_slice(br#"{"a":1} {"b":2}"#).is_err());
    }

    #[test]
    fn literal_prompt_neutralizes_slash_commands_and_at_references() {
        let blocks = encode_literal_prompt(vec!["/run @/etc/passwd".to_owned()], 4096)
            .expect("literal prompt should encode");
        let text = blocks[0]["text"].as_str().expect("text field");
        assert!(!text.starts_with('/'));
        assert!(!text.contains('@'));
        assert!(text.contains("\\u0040"));
    }
}
