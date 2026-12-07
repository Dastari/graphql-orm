//! Bounded server-sent-event decoding shared by HTTP provider adapters.

use crate::ProviderError;

/// Bounded `text/event-stream` frame decoder shared by provider adapters.
pub(super) struct SseDecoder {
    buffer: Vec<u8>,
    maximum_event_bytes: usize,
}

impl SseDecoder {
    /// Creates a decoder that rejects any single pending event above the bound.
    pub(super) fn new(maximum_event_bytes: usize) -> Self {
        Self {
            buffer: Vec::new(),
            maximum_event_bytes,
        }
    }

    /// Appends bytes and returns every complete `data:` payload. `[DONE]` and
    /// comment-only frames yield nothing.
    #[cfg(any(
        test,
        feature = "provider-openai-core",
        feature = "provider-xai-core",
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    ))]
    pub(super) fn push(&mut self, bytes: &[u8]) -> Result<Vec<String>, ProviderError> {
        self.push_frames(bytes, decode_sse_frame)
    }

    pub(super) fn push_frames<T>(
        &mut self,
        mut bytes: &[u8],
        decode: impl Fn(&[u8]) -> Result<Option<T>, ProviderError>,
    ) -> Result<Vec<T>, ProviderError> {
        let mut payloads = Vec::new();

        // If a partial event is buffered from an earlier chunk, complete only
        // that event first without copying unbounded trailing bytes into
        // `self.buffer`.
        if !self.buffer.is_empty() {
            let previous_len = self.buffer.len();
            let remaining_allowance = self.maximum_event_bytes.saturating_sub(previous_len);
            let take = remaining_allowance.min(bytes.len());
            self.buffer.extend_from_slice(&bytes[..take]);

            // No delimiter existed in `..previous_len`, so any new delimiter
            // must start at or after `previous_len.saturating_sub(3)` (for a
            // split `\r\n\r` + `\n` sequence).
            let search_start = previous_len.saturating_sub(3);
            if let Some((relative_position, delimiter_length)) =
                find_sse_delimiter(&self.buffer[search_start..])
            {
                let frame_end = search_start + relative_position;
                let event_end = frame_end + delimiter_length;
                let consumed_from_bytes = event_end - previous_len;
                let decoded = decode(&self.buffer[..frame_end]);
                self.buffer.clear();
                if let Some(payload) = decoded? {
                    payloads.push(payload);
                }
                bytes = &bytes[consumed_from_bytes..];
            } else if take < bytes.len() {
                return Err(ProviderError::Rejected);
            } else {
                return Ok(payloads);
            }
        }

        // `self.buffer` is empty here: scan `bytes` directly with a read cursor
        // so complete frames require zero buffer shifts and zero per-frame
        // heap allocations.
        let mut cursor = 0;
        while cursor < bytes.len() {
            let window_end = bytes
                .len()
                .min(cursor.saturating_add(self.maximum_event_bytes));
            if let Some((relative_position, delimiter_length)) =
                find_sse_delimiter(&bytes[cursor..window_end])
            {
                let frame_end = cursor + relative_position;
                let event_end = frame_end + delimiter_length;
                if let Some(payload) = decode(&bytes[cursor..frame_end])? {
                    payloads.push(payload);
                }
                cursor = event_end;
            } else if window_end < bytes.len() {
                return Err(ProviderError::Rejected);
            } else {
                self.buffer.extend_from_slice(&bytes[cursor..]);
                break;
            }
        }

        Ok(payloads)
    }

    /// Fails unless only whitespace remains after the stream ends.
    pub(super) fn finish(&self) -> Result<(), ProviderError> {
        if self.buffer.iter().all(u8::is_ascii_whitespace) {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }
}

fn find_sse_delimiter(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut index = 0;
    while index + 1 < bytes.len() {
        match bytes[index] {
            b'\n' if bytes[index + 1] == b'\n' => return Some((index, 2)),
            b'\r'
                if index + 3 < bytes.len()
                    && bytes[index + 1] == b'\n'
                    && bytes[index + 2] == b'\r'
                    && bytes[index + 3] == b'\n' =>
            {
                return Some((index, 4));
            }
            _ => index += 1,
        }
    }
    None
}

#[cfg(any(
    test,
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
fn decode_sse_frame(frame: &[u8]) -> Result<Option<String>, ProviderError> {
    let frame = std::str::from_utf8(frame).map_err(|_| ProviderError::Rejected)?;
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if data.is_empty() || data == "[DONE]" {
        Ok(None)
    } else {
        Ok(Some(data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_crlf_before_lf_delimiters_decode_in_order() {
        let mut decoder = SseDecoder::new(1024);
        let frames = decoder
            .push(b"data: first\r\n\r\ndata: second\n\n")
            .expect("mixed delimiters should decode as separate frames");
        assert_eq!(frames, vec!["first", "second"]);
        assert!(decoder.finish().is_ok());
    }

    #[test]
    fn multi_event_chunk_exceeding_per_event_limit_succeeds_when_each_event_fits() {
        let mut decoder = SseDecoder::new(20);
        // Four small events (12 bytes each = 48 bytes total > 20-byte per-event limit).
        let chunk = b"data: evt1\n\ndata: evt2\n\ndata: evt3\n\ndata: evt4\n\n";
        let frames = decoder
            .push(chunk)
            .expect("multi-event chunk with small frames should not be rejected");
        assert_eq!(frames, vec!["evt1", "evt2", "evt3", "evt4"]);
        assert!(decoder.finish().is_ok());
    }

    #[test]
    fn oversized_single_event_and_oversized_incomplete_event_are_rejected() {
        let mut complete_decoder = SseDecoder::new(16);
        assert!(matches!(
            complete_decoder.push(b"data: 0123456789abcdef\n\ndata: ok\n\n"),
            Err(ProviderError::Rejected)
        ));

        let mut incomplete_decoder = SseDecoder::new(16);
        assert!(matches!(
            incomplete_decoder.push(b"data: ok\n\ndata: 0123456789abcdef"),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn split_delimiters_and_multi_frame_cursor_draining_work_across_chunks() {
        let mut decoder = SseDecoder::new(24);
        assert!(decoder.push(b"data: one\r\n\r").unwrap().is_empty());
        let frames = decoder
            .push(b"\ndata: two\n\ndata: three\r\n\r\ndata: fo")
            .expect("split CRLF delimiter plus subsequent frames should decode");
        assert_eq!(frames, vec!["one", "two", "three"]);
        let tail = decoder
            .push(b"ur\n\n: keepalive\n\ndata: [DONE]\n\n")
            .expect("tail frame and sentinel should decode");
        assert_eq!(tail, vec!["four"]);
        assert!(decoder.finish().is_ok());
    }

    #[test]
    fn exact_event_byte_boundary_is_admitted_and_plus_one_is_rejected() {
        // `data: ab\n\n` is exactly 10 bytes.
        let mut exact = SseDecoder::new(10);
        assert_eq!(exact.push(b"data: ab\n\n").unwrap(), vec!["ab"]);
        assert!(exact.finish().is_ok());

        // Split across two chunks right at the 10-byte limit.
        let mut split_exact = SseDecoder::new(10);
        assert!(split_exact.push(b"data: ab\n").unwrap().is_empty());
        assert_eq!(split_exact.push(b"\n").unwrap(), vec!["ab"]);
        assert!(split_exact.finish().is_ok());

        // 10-byte event with a 9-byte limit is rejected whether single-chunk or split.
        let mut too_small_single = SseDecoder::new(9);
        assert!(matches!(
            too_small_single.push(b"data: ab\n\n"),
            Err(ProviderError::Rejected)
        ));
        let mut too_small_split = SseDecoder::new(9);
        assert!(too_small_split.push(b"data: ab\n").unwrap().is_empty());
        assert!(matches!(
            too_small_split.push(b"\n"),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn lf_before_crlf_and_many_frames_in_one_chunk_decode_without_corruption() {
        let mut decoder = SseDecoder::new(32);
        let mut chunk = Vec::new();
        for index in 0..250 {
            if index % 2 == 0 {
                chunk.extend_from_slice(format!("data: item-{index}\n\n").as_bytes());
            } else {
                chunk.extend_from_slice(format!("data: item-{index}\r\n\r\n").as_bytes());
            }
        }
        let frames = decoder
            .push(&chunk)
            .expect("250 mixed frames should decode");
        assert_eq!(frames.len(), 250);
        assert_eq!(frames[0], "item-0");
        assert_eq!(frames[1], "item-1");
        assert_eq!(frames[249], "item-249");
        assert!(decoder.finish().is_ok());
    }
}
