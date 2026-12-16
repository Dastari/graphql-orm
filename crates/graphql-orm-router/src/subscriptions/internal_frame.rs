//! Streaming WebSocket frame codec and zero-copy JSON envelope scanner for the
//! private engine-to-gateway connection.
//!
//! Keeps normal frames bounded in memory, keeps large `next` payloads as raw
//! UTF-8 [`Bytes`] slices instead of inflated `serde_json::Value` trees, and
//! drains any engine text frame above the codec buffer ceiling on the fly so a
//! single oversized result never resets the private connection or disrupts
//! sibling subscriptions.

use std::{cell::RefCell, ops::Range};

use hive_router::ntex::{
    codec::{Decoder, Encoder},
    util::{Buf as _, BytePages, BytesMut},
    web::ws,
    ws as ntex_ws,
};

/// Bytes retained from the start of a drained oversized text frame to extract
/// the internal operation `"id"`. Hive serializes `ServerMessage::Next` as
/// `{"type":"next","id":"<u64>","payload":...}`, so `"id"` sits within the
/// first ~40 bytes.
const OVERSIZED_PREFIX_BYTES: usize = 512;

/// One item decoded from the private engine-to-gateway WebSocket stream.
#[derive(Debug)]
pub(super) enum InternalFrame {
    /// A normal WebSocket frame within the codec buffer ceiling.
    Frame(ws::Frame),
    /// A text frame whose payload exceeded the codec buffer ceiling. Its body
    /// was drained without buffering and the stream remains synchronized at the
    /// next frame boundary; `prefix` holds up to [`OVERSIZED_PREFIX_BYTES`]
    /// bytes from the start of the JSON text.
    OversizedText { prefix: Vec<u8> },
}

enum DrainState {
    Idle,
    Draining { remaining: u64, prefix: Vec<u8> },
}

/// Client-mode WebSocket codec for the private loopback connection to Hive.
///
/// `hive-router` 0.3.27 (via `ntex::ws`) always encodes each `ws::Message::Text`
/// as a single unfragmented frame and never sends continuation frames. The
/// private client offers no WebSocket extension, so reserved bits stay clear.
/// Fragmented data frames or continuation frames from the private endpoint are
/// rejected as a protocol error instead of being reassembled or drained across
/// fragments.
pub(super) struct InternalWsCodec {
    inner: ntex_ws::Codec,
    max_frame_size: usize,
    state: RefCell<DrainState>,
}

impl InternalWsCodec {
    pub(super) fn new(max_frame_size: usize) -> Self {
        Self {
            inner: ntex_ws::Codec::new()
                .max_size(max_frame_size)
                .max_message_size(max_frame_size)
                .set_client_mode(),
            max_frame_size,
            state: RefCell::new(DrainState::Idle),
        }
    }
}

impl Encoder for InternalWsCodec {
    type Item = ws::Message;
    type Error = ntex_ws::error::ProtocolError;

    fn encode(&self, item: Self::Item, dst: &mut BytePages) -> Result<(), Self::Error> {
        self.inner.encode(item, dst)
    }
}

/// Peeks and validates the RFC 6455 unmasked server-to-client frame header
/// without consuming `src`. Returns `Ok(None)` when more header bytes are
/// needed.
fn peek_unmasked_header(
    src: &[u8],
) -> Result<Option<(usize, bool, u8, u64)>, ntex_ws::error::ProtocolError> {
    if src.len() < 2 {
        return Ok(None);
    }
    let fin = src[0] & 0x80 != 0;
    let reserved = src[0] & 0x70;
    if reserved != 0 {
        return Err(ntex_ws::error::ProtocolError::ReservedBits(reserved >> 4));
    }
    let opcode = src[0] & 0x0F;
    let masked = src[1] & 0x80 != 0;
    if masked {
        return Err(ntex_ws::error::ProtocolError::MaskedFrame);
    }
    let code = src[1] & 0x7F;
    let (header_len, payload_len) = match code {
        0..=125 => (2, u64::from(code)),
        126 => {
            if src.len() < 4 {
                return Ok(None);
            }
            let len = u16::from_be_bytes([src[2], src[3]]);
            if len < 126 {
                return Err(ntex_ws::error::ProtocolError::InvalidLengthEncoding);
            }
            (4, u64::from(len))
        }
        127 => {
            if src.len() < 10 {
                return Ok(None);
            }
            let len = u64::from_be_bytes([
                src[2], src[3], src[4], src[5], src[6], src[7], src[8], src[9],
            ]);
            // RFC 6455 §5.2 forbids the most significant bit of a 64-bit
            // payload length and requires minimal length encoding.
            if (len & (1 << 63)) != 0 || len <= u64::from(u16::MAX) {
                return Err(ntex_ws::error::ProtocolError::InvalidLengthEncoding);
            }
            (10, len)
        }
        _ => unreachable!("7-bit WebSocket length discriminator"),
    };
    // RFC 6455 §5.5 forbids control frames with payload length > 125 bytes or
    // fragmentation (`!fin`).
    if opcode >= 0x8 {
        if payload_len > 125 {
            let reported = usize::try_from(payload_len).unwrap_or(usize::MAX);
            return Err(ntex_ws::error::ProtocolError::InvalidLength(reported));
        }
        if !fin {
            let opcode = ntex_ws::OpCode::try_from(opcode)
                .map_err(|()| ntex_ws::error::ProtocolError::InvalidOpcode(opcode))?;
            return Err(ntex_ws::error::ProtocolError::FragmentedControlFrame(
                opcode,
            ));
        }
    }
    Ok(Some((header_len, fin, opcode, payload_len)))
}

impl Decoder for InternalWsCodec {
    type Item = InternalFrame;
    type Error = ntex_ws::error::ProtocolError;

    fn decode(&self, src: &mut BytesMut) -> Result<Option<Self::Item>, Self::Error> {
        loop {
            let mut state = self.state.borrow_mut();
            match &mut *state {
                DrainState::Draining { remaining, prefix } => {
                    if *remaining > 0 {
                        if src.is_empty() {
                            return Ok(None);
                        }
                        let take = usize::try_from((src.len() as u64).min(*remaining))
                            .unwrap_or(src.len());
                        if prefix.len() < OVERSIZED_PREFIX_BYTES {
                            let copy = take.min(OVERSIZED_PREFIX_BYTES - prefix.len());
                            prefix.extend_from_slice(&src[..copy]);
                        }
                        src.advance(take);
                        *remaining -= take as u64;
                        if *remaining > 0 {
                            return Ok(None);
                        }
                    }
                    let taken_prefix = std::mem::take(prefix);
                    *state = DrainState::Idle;
                    return Ok(Some(InternalFrame::OversizedText {
                        prefix: taken_prefix,
                    }));
                }
                DrainState::Idle => {
                    let Some((header_len, fin, opcode, payload_len)) = peek_unmasked_header(src)?
                    else {
                        return Ok(None);
                    };
                    // Hive never fragments WebSocket messages; reject any
                    // continuation or non-final data frame explicitly.
                    if opcode == 0x0 || (opcode < 0x8 && !fin) {
                        tracing::warn!(
                            opcode,
                            fin,
                            "private subscription endpoint sent unsupported fragmented WebSocket frame"
                        );
                        return Err(ntex_ws::error::ProtocolError::ContinuationNotStarted);
                    }
                    if opcode == 0x1 && payload_len > self.max_frame_size as u64 {
                        src.advance(header_len);
                        *state = DrainState::Draining {
                            remaining: payload_len,
                            prefix: Vec::new(),
                        };
                        continue;
                    }
                    drop(state);
                    return self
                        .inner
                        .decode(src)
                        .map(|opt| opt.map(InternalFrame::Frame));
                }
            }
        }
    }
}

/// Top-level fields extracted from a complete `graphql-transport-ws` `next`
/// JSON frame without inflating `payload` into a `serde_json::Value` tree.
#[derive(Debug, Eq, PartialEq)]
pub(super) struct NextEnvelope {
    pub(super) internal_id: String,
    pub(super) payload_range: Range<usize>,
}

/// Result of scanning the top-level JSON object of an internal text frame.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum ParsedEnvelope {
    Next(NextEnvelope),
    Other { internal_id: Option<String> },
}

fn skip_ws(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }
    pos
}

/// Advances past a JSON string starting at `bytes[pos] == b'"'`, returning the
/// index immediately after the closing quote.
fn skip_json_string(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos) != Some(&b'"') {
        return None;
    }
    let mut index = pos + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'"' => return Some(index + 1),
            b'\\' => {
                index += 1;
                if index >= bytes.len() {
                    return None;
                }
                if bytes[index] == b'u' {
                    index += 5;
                } else {
                    index += 1;
                }
            }
            byte if byte < 0x20 => return None,
            _ => index += 1,
        }
    }
    None
}

fn decode_json_string(slice: &[u8]) -> Option<String> {
    serde_json::from_slice::<String>(slice).ok()
}

/// Iteratively skips one JSON value starting at `pos` (without recursion),
/// returning the index immediately after the value.
fn skip_json_value(bytes: &[u8], pos: usize) -> Option<usize> {
    #[derive(Clone, Copy)]
    enum Container {
        Object,
        Array,
    }

    let mut pos = skip_ws(bytes, pos);
    let mut stack: Vec<Container> = Vec::new();

    loop {
        // Parse one value at `pos`.
        let byte = *bytes.get(pos)?;
        match byte {
            b'"' => {
                pos = skip_json_string(bytes, pos)?;
            }
            b'{' => {
                pos = skip_ws(bytes, pos + 1);
                if bytes.get(pos) == Some(&b'}') {
                    pos += 1;
                } else {
                    // Expect key string next.
                    let key_end = skip_json_string(bytes, pos)?;
                    pos = skip_ws(bytes, key_end);
                    if bytes.get(pos) != Some(&b':') {
                        return None;
                    }
                    pos = skip_ws(bytes, pos + 1);
                    stack.push(Container::Object);
                    continue;
                }
            }
            b'[' => {
                pos = skip_ws(bytes, pos + 1);
                if bytes.get(pos) == Some(&b']') {
                    pos += 1;
                } else {
                    stack.push(Container::Array);
                    continue;
                }
            }
            b't' => {
                if bytes.get(pos..pos + 4) != Some(b"true") {
                    return None;
                }
                pos += 4;
            }
            b'f' => {
                if bytes.get(pos..pos + 5) != Some(b"false") {
                    return None;
                }
                pos += 5;
            }
            b'n' => {
                if bytes.get(pos..pos + 4) != Some(b"null") {
                    return None;
                }
                pos += 4;
            }
            b'-' | b'0'..=b'9' => {
                if bytes[pos] == b'-' {
                    pos += 1;
                }
                let start = pos;
                while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                    pos += 1;
                }
                if pos == start {
                    return None;
                }
                if bytes.get(pos) == Some(&b'.') {
                    pos += 1;
                    let frac_start = pos;
                    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                        pos += 1;
                    }
                    if pos == frac_start {
                        return None;
                    }
                }
                if matches!(bytes.get(pos), Some(b'e' | b'E')) {
                    pos += 1;
                    if matches!(bytes.get(pos), Some(b'+' | b'-')) {
                        pos += 1;
                    }
                    let exp_start = pos;
                    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                        pos += 1;
                    }
                    if pos == exp_start {
                        return None;
                    }
                }
            }
            _ => return None,
        }

        // We just finished one complete value; unwind enclosing containers.
        loop {
            let Some(top) = stack.pop() else {
                return Some(pos);
            };
            pos = skip_ws(bytes, pos);
            match top {
                Container::Object => match bytes.get(pos)? {
                    b'}' => pos += 1,
                    b',' => {
                        pos = skip_ws(bytes, pos + 1);
                        let key_end = skip_json_string(bytes, pos)?;
                        pos = skip_ws(bytes, key_end);
                        if bytes.get(pos) != Some(&b':') {
                            return None;
                        }
                        pos = skip_ws(bytes, pos + 1);
                        stack.push(Container::Object);
                        break;
                    }
                    _ => return None,
                },
                Container::Array => match bytes.get(pos)? {
                    b']' => pos += 1,
                    b',' => {
                        pos = skip_ws(bytes, pos + 1);
                        stack.push(Container::Array);
                        break;
                    }
                    _ => return None,
                },
            }
        }
    }
}

/// Scans a complete UTF-8 JSON object from the private engine endpoint.
///
/// For `type == "next"` messages carrying both `"id"` and `"payload"`, returns
/// the exact byte range of `"payload"` without parsing `"payload"` into a
/// `serde_json::Value` tree.
pub(super) fn scan_envelope(bytes: &[u8]) -> Option<ParsedEnvelope> {
    std::str::from_utf8(bytes).ok()?;
    let mut pos = skip_ws(bytes, 0);
    if bytes.get(pos) != Some(&b'{') {
        return None;
    }
    pos = skip_ws(bytes, pos + 1);
    let mut kind: Option<String> = None;
    let mut internal_id: Option<String> = None;
    let mut payload_range: Option<Range<usize>> = None;

    if bytes.get(pos) == Some(&b'}') {
        pos = skip_ws(bytes, pos + 1);
        return (pos == bytes.len()).then_some(ParsedEnvelope::Other { internal_id: None });
    }

    loop {
        let key_start = pos;
        let key_end = skip_json_string(bytes, key_start)?;
        let key = decode_json_string(&bytes[key_start..key_end])?;
        pos = skip_ws(bytes, key_end);
        if bytes.get(pos) != Some(&b':') {
            return None;
        }
        let val_start = skip_ws(bytes, pos + 1);
        let val_end = skip_json_value(bytes, val_start)?;
        match key.as_str() {
            "type" => kind = decode_json_string(&bytes[val_start..val_end]),
            "id" => internal_id = decode_json_string(&bytes[val_start..val_end]),
            "payload" => payload_range = Some(val_start..val_end),
            _ => {}
        }
        pos = skip_ws(bytes, val_end);
        match bytes.get(pos)? {
            b',' => pos = skip_ws(bytes, pos + 1),
            b'}' => {
                pos = skip_ws(bytes, pos + 1);
                break;
            }
            _ => return None,
        }
    }

    if pos != bytes.len() {
        return None;
    }

    if kind.as_deref() == Some("next")
        && let (Some(internal_id), Some(payload_range)) = (internal_id.clone(), payload_range)
    {
        return Some(ParsedEnvelope::Next(NextEnvelope {
            internal_id,
            payload_range,
        }));
    }

    Some(ParsedEnvelope::Other { internal_id })
}

/// Extracts the top-level `"id"` string from a truncated JSON prefix of an
/// oversized engine text frame.
pub(super) fn extract_prefix_id(prefix: &[u8]) -> Option<String> {
    let mut pos = skip_ws(prefix, 0);
    if prefix.get(pos) != Some(&b'{') {
        return None;
    }
    pos = skip_ws(prefix, pos + 1);
    while pos < prefix.len() {
        if prefix[pos] == b'}' {
            return None;
        }
        let key_start = pos;
        let key_end = skip_json_string(prefix, key_start)?;
        let key = decode_json_string(&prefix[key_start..key_end])?;
        pos = skip_ws(prefix, key_end);
        if prefix.get(pos) != Some(&b':') {
            return None;
        }
        let val_start = skip_ws(prefix, pos + 1);
        if key == "id" {
            let val_end = skip_json_string(prefix, val_start)?;
            return decode_json_string(&prefix[val_start..val_end]);
        }
        if key == "payload" {
            return None;
        }
        let val_end = skip_json_value(prefix, val_start)?;
        pos = skip_ws(prefix, val_end);
        if prefix.get(pos) != Some(&b',') {
            return None;
        }
        pos = skip_ws(prefix, pos + 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_unmasked_frame(opcode: u8, fin: bool, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(if fin { 0x80 } else { 0x00 } | opcode);
        match payload.len() {
            0..=125 => out.push(payload.len() as u8),
            126..=65_535 => {
                out.push(126);
                out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            _ => {
                out.push(127);
                out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn codec_drains_oversized_single_frame_and_stays_aligned_for_next_frame() {
        let codec = InternalWsCodec::new(256);
        let big_payload = format!(
            r#"{{"type":"next","id":"42","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "a".repeat(2_000)
        );
        let small_payload = r#"{"type":"next","id":"7","payload":{"data":{"v":"ok"}}}"#;

        let mut wire = encode_unmasked_frame(0x1, true, big_payload.as_bytes());
        wire.extend_from_slice(&encode_unmasked_frame(0x1, true, small_payload.as_bytes()));

        // Feed in small chunks to exercise incremental draining across read boundaries.
        let mut src = BytesMut::new();
        let mut decoded = Vec::new();
        for chunk in wire.chunks(37) {
            src.extend_from_slice(chunk);
            while let Some(item) = codec.decode(&mut src).expect("codec must not error") {
                decoded.push(item);
            }
        }
        assert!(src.is_empty());
        assert_eq!(decoded.len(), 2);
        match &decoded[0] {
            InternalFrame::OversizedText { prefix } => {
                assert_eq!(prefix.len(), OVERSIZED_PREFIX_BYTES);
                assert_eq!(extract_prefix_id(prefix).as_deref(), Some("42"));
            }
            other => panic!("expected OversizedText, got {other:?}"),
        }
        match &decoded[1] {
            InternalFrame::Frame(ws::Frame::Text(bytes)) => {
                assert_eq!(bytes.as_ref(), small_payload.as_bytes());
            }
            other => panic!("expected sibling Frame::Text, got {other:?}"),
        }
    }

    #[test]
    fn codec_refuses_fragmented_and_continuation_frames_from_engine() {
        let codec = InternalWsCodec::new(128);
        let mut fragmented = BytesMut::from(
            encode_unmasked_frame(0x1, false, br#"{"type":"next","id":"1"}"#).as_slice(),
        );
        assert!(matches!(
            codec.decode(&mut fragmented),
            Err(ntex_ws::error::ProtocolError::ContinuationNotStarted)
        ));

        let mut oversized_fragmented =
            BytesMut::from(encode_unmasked_frame(0x1, false, &vec![b'a'; 256]).as_slice());
        assert!(matches!(
            codec.decode(&mut oversized_fragmented),
            Err(ntex_ws::error::ProtocolError::ContinuationNotStarted)
        ));

        let mut continuation = BytesMut::from(encode_unmasked_frame(0x0, true, b"tail").as_slice());
        assert!(matches!(
            codec.decode(&mut continuation),
            Err(ntex_ws::error::ProtocolError::ContinuationNotStarted)
        ));
    }

    #[test]
    fn codec_refuses_rfc6455_forbidden_header_lengths() {
        let codec = InternalWsCodec::new(128);

        // 64-bit payload length with most significant bit set (RFC 6455 §5.2).
        let mut msb_set = BytesMut::new();
        msb_set.extend_from_slice(&[0x81, 127]);
        msb_set.extend_from_slice(&(1_u64 << 63 | 256).to_be_bytes());
        msb_set.extend_from_slice(&encode_unmasked_frame(0x1, true, b"after"));
        assert!(matches!(
            codec.decode(&mut msb_set),
            Err(ntex_ws::error::ProtocolError::InvalidLengthEncoding)
        ));

        // Non-minimal 16-bit encoding for length < 126.
        let mut non_minimal_16 = BytesMut::new();
        non_minimal_16.extend_from_slice(&[0x81, 126]);
        non_minimal_16.extend_from_slice(&10_u16.to_be_bytes());
        non_minimal_16.extend_from_slice(&[b'x'; 10]);
        assert!(matches!(
            codec.decode(&mut non_minimal_16),
            Err(ntex_ws::error::ProtocolError::InvalidLengthEncoding)
        ));

        // Non-minimal 64-bit encoding for length <= u16::MAX.
        let mut non_minimal_64 = BytesMut::new();
        non_minimal_64.extend_from_slice(&[0x81, 127]);
        non_minimal_64.extend_from_slice(&200_u64.to_be_bytes());
        non_minimal_64.extend_from_slice(&[b'x'; 200]);
        assert!(matches!(
            codec.decode(&mut non_minimal_64),
            Err(ntex_ws::error::ProtocolError::InvalidLengthEncoding)
        ));

        // Control frame (Ping) with payload > 125 bytes (RFC 6455 §5.5).
        let mut long_ping =
            BytesMut::from(encode_unmasked_frame(0x9, true, &[b'p'; 126]).as_slice());
        assert!(matches!(
            codec.decode(&mut long_ping),
            Err(ntex_ws::error::ProtocolError::InvalidLength(126))
        ));

        // Fragmented control frame (`!fin`, RFC 6455 §5.5).
        let mut fragmented_ping =
            BytesMut::from(encode_unmasked_frame(0x9, false, b"hb").as_slice());
        assert!(matches!(
            codec.decode(&mut fragmented_ping),
            Err(ntex_ws::error::ProtocolError::FragmentedControlFrame(
                ntex_ws::OpCode::Ping
            ))
        ));

        // Reserved bits without a negotiated extension, also on a frame
        // that would otherwise be drained as oversized.
        let mut reserved = BytesMut::from(encode_unmasked_frame(0x1, true, b"{}").as_slice());
        reserved[0] |= 0x40;
        assert!(matches!(
            codec.decode(&mut reserved),
            Err(ntex_ws::error::ProtocolError::ReservedBits(0b100))
        ));
        let mut reserved_oversized =
            BytesMut::from(encode_unmasked_frame(0x1, true, &[b'a'; 256]).as_slice());
        reserved_oversized[0] |= 0x10;
        assert!(matches!(
            codec.decode(&mut reserved_oversized),
            Err(ntex_ws::error::ProtocolError::ReservedBits(0b001))
        ));
    }

    #[test]
    fn envelope_scanner_handles_both_key_orders_and_escapes() {
        let hive = br#"{"type":"next","id":"12","payload":{"data":{"msg":"a\"b\\c\n"}}}"#;
        let ParsedEnvelope::Next(env) = scan_envelope(hive).unwrap() else {
            panic!("expected Next");
        };
        assert_eq!(env.internal_id, "12");
        assert_eq!(&hive[env.payload_range], br#"{"data":{"msg":"a\"b\\c\n"}}"#);

        let alpha = br#" { "id" : "ab\"c" , "payload" : [ 1, -2.5e+1, true, false, null, {} ] , "type" : "next" } "#;
        let ParsedEnvelope::Next(env) = scan_envelope(alpha).unwrap() else {
            panic!("expected Next");
        };
        assert_eq!(env.internal_id, "ab\"c");
        assert_eq!(
            &alpha[env.payload_range],
            br#"[ 1, -2.5e+1, true, false, null, {} ]"#
        );

        assert_eq!(
            extract_prefix_id(br#"{"id":"77","payload":{"data":"truncated"#).as_deref(),
            Some("77")
        );
        assert_eq!(
            extract_prefix_id(br#"{"type":"next","id":"88","payload":{"data":"truncated"#)
                .as_deref(),
            Some("88")
        );
        assert!(scan_envelope(br#"{"type":"next","id":"1","payload":{}} trailing"#).is_none());
    }
}
