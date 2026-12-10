//! Core state and pending-tool types for [`AnthropicEventNormalizer`].

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::super::constants::MAXIMUM_VISIBLE_TEXT_BYTES;
use crate::ProviderError;
use crate::providers::http;

pub(super) enum ContentBlockState {
    Text,
    Tool {
        call_id: String,
        tool_id: String,
        fragments: Vec<String>,
        arguments: String,
    },
}

/// One closed `tool_use` block held back until the stop reason says whether
/// the request is complete. `arguments` is `None` when the accumulated input
/// is not a JSON object, which is what an output-limit cut leaves behind.
pub(super) struct PendingToolCall {
    pub(super) call_id: String,
    pub(super) tool_id: String,
    pub(super) fragments: Vec<String>,
    pub(super) arguments: Option<Value>,
}

pub(in crate::providers::anthropic) struct AnthropicEventNormalizer {
    expected_model: String,
    /// The one other identifier the deployment accepts for `expected_model`.
    pinned_snapshot: Option<String>,
    pub(super) offered_tools: BTreeMap<String, String>,
    pub(super) blocks: BTreeMap<u64, ContentBlockState>,
    pub(super) completed_indices: BTreeSet<u64>,
    pub(super) call_ids: BTreeSet<String>,
    pub(super) pending_tools: Vec<PendingToolCall>,
    pub(super) started: bool,
    pub(super) stop_reason: Option<String>,
    pub(super) input_tokens: Option<u64>,
    pub(super) cached_input_tokens: Option<u64>,
    pub(super) output_tokens: Option<u64>,
    pub(super) maximum_output_tokens: u64,
    pub(super) maximum_visible_text_bytes: usize,
    pub(in crate::providers::anthropic) visible_text_bytes: usize,
    pub(super) wire_events: usize,
}

impl AnthropicEventNormalizer {
    pub(in crate::providers::anthropic) fn new(
        expected_model: String,
        offered_tools: BTreeMap<String, String>,
        maximum_output_tokens: u64,
    ) -> Self {
        let maximum_visible_text_bytes = usize::try_from(
            maximum_output_tokens
                .saturating_mul(64)
                .min(MAXIMUM_VISIBLE_TEXT_BYTES as u64),
        )
        .unwrap_or(MAXIMUM_VISIBLE_TEXT_BYTES);
        Self {
            expected_model,
            pinned_snapshot: None,
            offered_tools,
            blocks: BTreeMap::new(),
            completed_indices: BTreeSet::new(),
            call_ids: BTreeSet::new(),
            pending_tools: Vec::new(),
            started: false,
            stop_reason: None,
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: None,
            maximum_output_tokens,
            maximum_visible_text_bytes,
            visible_text_bytes: 0,
            wire_events: 0,
        }
    }

    pub(in crate::providers::anthropic) fn with_pinned_snapshot(
        mut self,
        pinned_snapshot: Option<String>,
    ) -> Self {
        self.pinned_snapshot = pinned_snapshot;
        self
    }

    pub(super) fn accepts_model(&self, model: Option<&str>) -> bool {
        model.is_some_and(|model| match self.pinned_snapshot.as_deref() {
            // A declared pin is exact: the requested identifier or the pinned
            // one, never another snapshot the alias later moves to.
            Some(pinned) => model == self.expected_model || model == pinned,
            None => http::echoed_model_matches(&self.expected_model, model),
        })
    }

    pub(in crate::providers::anthropic) fn finish(&self) -> Result<(), ProviderError> {
        if !self.started && self.stop_reason.is_some() && self.blocks.is_empty() {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }
}
