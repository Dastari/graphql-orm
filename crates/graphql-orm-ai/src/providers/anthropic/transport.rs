//! HTTP status classification, SSE frame decoding, and normalized stream wiring
//! for the native Anthropic Messages API adapter.

use std::collections::BTreeMap;

use futures::StreamExt;

use super::constants::MAXIMUM_SSE_EVENT_BYTES;
use super::normalizer::AnthropicEventNormalizer;
use crate::providers::sse::SseDecoder;
use crate::{ProviderError, ProviderEventStream};

pub(super) fn classify_status(status: reqwest::StatusCode) -> ProviderError {
    match status.as_u16() {
        401 | 403 => ProviderError::CredentialUnavailable,
        408 | 425 | 429 => ProviderError::RateLimited,
        500..=599 => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}

pub(super) struct SseFrame {
    pub(super) event: String,
    pub(super) data: String,
}

fn decode_sse_frame(frame: &[u8]) -> Result<Option<SseFrame>, ProviderError> {
    let frame = std::str::from_utf8(frame).map_err(|_| ProviderError::Rejected)?;
    let mut event = None;
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            if event.is_some() {
                return Err(ProviderError::Rejected);
            }
            event = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if event.is_none() && data.is_empty() {
        Ok(None)
    } else {
        let event = event
            .filter(|value| !value.is_empty())
            .ok_or(ProviderError::Rejected)?;
        if data.is_empty() {
            return Err(ProviderError::Rejected);
        }
        Ok(Some(SseFrame { event, data }))
    }
}

pub(super) fn normalized_stream(
    response: reqwest::Response,
    expected_model: String,
    pinned_snapshot: Option<String>,
    offered_tools: BTreeMap<String, String>,
    maximum_output_tokens: u64,
) -> ProviderEventStream {
    Box::pin(async_stream::try_stream! {
        let mut bytes = response.bytes_stream();
        let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
        let mut normalizer = AnthropicEventNormalizer::new(
            expected_model,
            offered_tools,
            maximum_output_tokens,
        )
        .with_pinned_snapshot(pinned_snapshot);
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
            for frame in decoder.push_frames(&chunk, decode_sse_frame)? {
                for event in normalizer.normalize(frame)? {
                    yield event;
                }
            }
        }
        decoder.finish()?;
        normalizer.finish()?;
    })
}
