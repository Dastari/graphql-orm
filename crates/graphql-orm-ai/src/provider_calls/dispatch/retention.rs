//! Bounded provider-event retention and adjacent delta compaction.

use super::super::limits::AiProviderCallLimits;
use crate::{AiError, ProviderEvent};

// Transport fragment boundaries carry no semantic identity. Compact only
// adjacent matching deltas, never lifecycle events or distinct tool calls.
// Track the last serialized size so appending tiny fragments stays linear in
// incoming bytes instead of repeatedly serializing the growing retained text.
pub(in crate::provider_calls) fn retain_provider_event(
    events: &mut Vec<ProviderEvent>,
    last_event_bytes: &mut usize,
    event: &ProviderEvent,
    event_bytes: usize,
    limits: AiProviderCallLimits,
) -> Result<(), AiError> {
    if event_bytes > limits.maximum_event_bytes {
        return Err(AiError::ProviderFailed);
    }
    let adjacent = match (events.last_mut(), event) {
        (Some(ProviderEvent::TextDelta { text: previous }), ProviderEvent::TextDelta { text })
        | (
            Some(ProviderEvent::ReasoningSummaryDelta { text: previous }),
            ProviderEvent::ReasoningSummaryDelta { text },
        ) => Some((previous, text)),
        (
            Some(ProviderEvent::ToolArgumentsDelta {
                call_id: previous_id,
                delta: previous,
            }),
            ProviderEvent::ToolArgumentsDelta { call_id, delta },
        ) if previous_id == call_id => Some((previous, delta)),
        _ => None,
    };
    if let Some((previous, delta)) = adjacent {
        // JSON string encoding is additive after removing its two quote bytes,
        // including escaped characters and multibyte UTF-8.
        let added_bytes = serde_json::to_vec(delta)
            .map_err(|_| AiError::ProviderFailed)?
            .len()
            .checked_sub(2)
            .ok_or(AiError::ProviderFailed)?;
        let merged_bytes = last_event_bytes
            .checked_add(added_bytes)
            .ok_or(AiError::ProviderFailed)?;
        if merged_bytes <= limits.maximum_event_bytes {
            previous.push_str(delta);
            *last_event_bytes = merged_bytes;
            return Ok(());
        }
    }
    if events.len() >= limits.maximum_events {
        return Err(AiError::ProviderFailed);
    }
    events.push(event.clone());
    *last_event_bytes = event_bytes;
    Ok(())
}
