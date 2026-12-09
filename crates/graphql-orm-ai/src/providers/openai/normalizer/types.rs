//! Core state and tool-binding types for [`OpenAiEventNormalizer`].

use std::collections::{BTreeMap, BTreeSet};

use super::super::constants::MAXIMUM_RESPONSES_VISIBLE_BYTES;
use crate::{OpenAiStrictToolProjection, ProviderError, ProviderEvent};

#[derive(Clone, Debug)]
pub(super) struct FunctionCallState {
    pub(super) call_id: String,
    pub(super) arguments: String,
    pub(super) projection: Option<OpenAiStrictToolProjection>,
}

#[derive(Clone, Debug)]
pub(in crate::providers::openai) struct OpenAiToolBinding {
    pub(in crate::providers::openai) tool_id: String,
    pub(in crate::providers::openai) projection: Option<OpenAiStrictToolProjection>,
}

pub(in crate::providers::openai) struct OpenAiEventNormalizer {
    pub(super) expected_model: String,
    pub(super) maximum_output_tokens: Option<u64>,
    pub(super) tool_bindings: BTreeMap<String, OpenAiToolBinding>,
    pub(super) allowed_builtin_kinds: BTreeSet<String>,
    pub(super) maximum_reasoning_summary_bytes: Option<u64>,
    pub(super) function_calls: BTreeMap<String, FunctionCallState>,
    pub(super) builtin_calls: BTreeMap<String, (String, String)>,
    pub(super) message_output_indices: BTreeMap<String, u32>,
    pub(super) seen_call_ids: BTreeSet<String>,
    pub(super) completed_calls: BTreeSet<String>,
    /// Function-call events held until the response completes. An
    /// output-limit stop can cut a request off, and a started call cannot be
    /// withdrawn once it reaches the executor.
    pub(super) held_tool_events: Vec<ProviderEvent>,
    pub(super) response_id: Option<String>,
    pub(super) started: bool,
    pub(super) completed: bool,
    pub(super) answered_text: bool,
    pub(in crate::providers::openai) visible_bytes: usize,
    pub(super) reasoning_summary_bytes: u64,
    pub(super) wire_events: usize,
}

impl OpenAiEventNormalizer {
    pub(in crate::providers::openai) fn new(
        expected_model: String,
        maximum_output_tokens: Option<u64>,
        tool_bindings: BTreeMap<String, OpenAiToolBinding>,
        allowed_builtin_kinds: BTreeSet<String>,
        maximum_reasoning_summary_bytes: Option<u64>,
    ) -> Self {
        Self {
            expected_model,
            maximum_output_tokens,
            tool_bindings,
            allowed_builtin_kinds,
            maximum_reasoning_summary_bytes,
            function_calls: BTreeMap::new(),
            builtin_calls: BTreeMap::new(),
            message_output_indices: BTreeMap::new(),
            seen_call_ids: BTreeSet::new(),
            completed_calls: BTreeSet::new(),
            held_tool_events: Vec::new(),
            response_id: None,
            started: false,
            completed: false,
            answered_text: false,
            visible_bytes: 0,
            reasoning_summary_bytes: 0,
            wire_events: 0,
        }
    }

    pub(super) fn record_visible_bytes(&mut self, additional: usize) -> Result<(), ProviderError> {
        self.visible_bytes = self
            .visible_bytes
            .checked_add(additional)
            .filter(|bytes| *bytes <= MAXIMUM_RESPONSES_VISIBLE_BYTES)
            .ok_or(ProviderError::Rejected)?;
        Ok(())
    }

    pub(in crate::providers::openai) fn finish(&self) -> Result<(), ProviderError> {
        if self.started && self.completed {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }
}
