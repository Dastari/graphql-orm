//! Provider stream consumption, frame/byte bounds, event validation, and live coalescing.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Mutex;

use super::super::dynamic_tools::DynamicToolResponder;
use super::super::executor::{AiProviderCallExecutor, valid_provider_call_id};
use super::super::result::AiProviderToolCall;
use super::live::{LiveProviderPoll, LiveStreamPersistence, next_live_provider_event};
use super::retention::retain_provider_event;
use super::transport::DispatchedProviderTurn;
use crate::orm_support::heap_future;
use crate::{
    AiError, AiProviderFailureCategory, AiRunLease, ModelRequest, ProviderError, ProviderEvent,
};

pub(super) struct NormalizedProviderStream {
    pub(super) events: Vec<ProviderEvent>,
    pub(super) usage: Option<(u64, u64, u64)>,
    pub(super) provider_response_id: Option<String>,
    pub(super) completed: bool,
    pub(super) started_tool_calls: BTreeMap<String, String>,
    pub(super) completed_tool_calls: BTreeMap<String, AiProviderToolCall>,
    pub(super) tool_call_order: Vec<String>,
    pub(super) started_builtin_calls: BTreeMap<String, String>,
    pub(super) completed_builtin_calls: BTreeSet<String>,
    pub(super) stateless_native_item_rejected: bool,
}

struct StreamValidationContext<'a> {
    request_snapshot: &'a ModelRequest,
    offered_tools: &'a BTreeMap<String, crate::provider::ModelToolOffer>,
    offered_builtin_kinds: &'a BTreeSet<&'static str>,
    maximum_normalized_builtin_tool_calls: usize,
    dynamic_responder: Option<&'a Arc<DynamicToolResponder>>,
}

impl AiProviderCallExecutor {
    pub(super) async fn consume_provider_stream(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        turn: &mut DispatchedProviderTurn,
    ) -> Result<NormalizedProviderStream, AiError> {
        let mut state = NormalizedProviderStream {
            events: Vec::new(),
            usage: None,
            provider_response_id: None,
            completed: false,
            started_tool_calls: BTreeMap::new(),
            completed_tool_calls: BTreeMap::new(),
            tool_call_order: Vec::new(),
            started_builtin_calls: BTreeMap::new(),
            completed_builtin_calls: BTreeSet::new(),
            stateless_native_item_rejected: false,
        };
        let mut last_retained_event_bytes = 0;
        let mut total_bytes = 0usize;
        let mut tool_argument_bytes = BTreeMap::<String, usize>::new();
        let mut reasoning_summary_bytes = 0_u64;
        let mut live_persistence = LiveStreamPersistence::new(
            self,
            &turn.budget_scope,
            &turn.correlation_id,
            &turn.provider_kind,
            &turn.provider_model,
            turn.reservation.id(),
        );
        let validation_context = StreamValidationContext {
            request_snapshot: &turn.request_snapshot,
            offered_tools: &turn.offered_tools,
            offered_builtin_kinds: &turn.offered_builtin_kinds,
            maximum_normalized_builtin_tool_calls: turn.maximum_normalized_builtin_tool_calls,
            dynamic_responder: turn.dynamic_responder.as_ref(),
        };

        loop {
            let item = if live_persistence.is_enabled() {
                match heap_future(|| {
                    next_live_provider_event(
                        &mut turn.stream,
                        lease_state,
                        self.live_delta_limits.maximum_delay(),
                    )
                })
                .await
                {
                    LiveProviderPoll::Event(item) => item,
                    LiveProviderPoll::Flush(active_lease) => {
                        live_persistence
                            .flush_due(self, &active_lease, state.provider_response_id.as_deref())
                            .await?;
                        continue;
                    }
                }
            } else {
                turn.stream.next().await
            };
            let Some(item) = item else {
                break;
            };
            if state.stateless_native_item_rejected {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolViolation);
                return Err(AiError::ProviderFailed);
            }
            let event = match item {
                Ok(event) => event,
                Err(error @ ProviderError::StatelessNativeItemRejected) => {
                    self.record_provider_error(&error);
                    state.stateless_native_item_rejected = true;
                    continue;
                }
                Err(error) => {
                    return Err(self.classify_dispatched_provider_error(&error));
                }
            };
            let event_bytes = serde_json::to_vec(&event)
                .map_err(|_| AiError::ProviderFailed)?
                .len();
            total_bytes = total_bytes
                .checked_add(event_bytes)
                .ok_or(AiError::ProviderFailed)?;
            if event_bytes > self.limits.maximum_event_bytes
                || total_bytes > self.limits.maximum_total_event_bytes
            {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolFrameLimit);
                return Err(AiError::ProviderFailed);
            }
            retain_provider_event(
                &mut state.events,
                &mut last_retained_event_bytes,
                &event,
                event_bytes,
                self.limits,
            )
            .inspect_err(|_| {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolFrameLimit);
            })?;
            self.apply_provider_event(
                &event,
                &validation_context,
                &mut state,
                &mut tool_argument_bytes,
                &mut reasoning_summary_bytes,
            )
            .await?;
            live_persistence
                .push_event(
                    self,
                    lease_state,
                    &event,
                    state.provider_response_id.as_deref(),
                )
                .await?;
        }
        live_persistence
            .flush_all(self, lease_state, state.provider_response_id.as_deref())
            .await?;

        Ok(state)
    }

    async fn apply_provider_event(
        &self,
        event: &ProviderEvent,
        context: &StreamValidationContext<'_>,
        state: &mut NormalizedProviderStream,
        tool_argument_bytes: &mut BTreeMap<String, usize>,
        reasoning_summary_bytes: &mut u64,
    ) -> Result<(), AiError> {
        match event {
            ProviderEvent::ResponseStarted { response_id }
            | ProviderEvent::ResponseCompleted { response_id } => {
                if response_id
                    .as_ref()
                    .is_some_and(|value| value.len() > 1_024)
                {
                    return Err(AiError::ProviderFailed);
                }
                if response_id.is_some() {
                    state.provider_response_id.clone_from(response_id);
                }
                if matches!(event, ProviderEvent::ResponseCompleted { .. }) {
                    state.completed = true;
                }
            }
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            } => state.usage = Some((*input_tokens, *output_tokens, *cached_input_tokens)),
            ProviderEvent::ReasoningSummaryDelta { text } => {
                let maximum = context
                    .request_snapshot
                    .reasoning_summary
                    .maximum_bytes()
                    .ok_or(AiError::ProviderFailed)?;
                *reasoning_summary_bytes = reasoning_summary_bytes
                    .checked_add(u64::try_from(text.len()).map_err(|_| AiError::ProviderFailed)?)
                    .filter(|bytes| *bytes <= maximum)
                    .ok_or(AiError::ProviderFailed)?;
            }
            ProviderEvent::Citation { citation } => {
                citation.validate().map_err(|_| AiError::ProviderFailed)?;
            }
            ProviderEvent::ToolCallStarted { call_id, tool_id } => {
                if !valid_provider_call_id(call_id)
                    || !context.offered_tools.contains_key(tool_id)
                    || state.started_tool_calls.contains_key(call_id)
                    || state.started_builtin_calls.contains_key(call_id)
                    || state.tool_call_order.len() >= self.limits.maximum_tool_calls
                {
                    return Err(AiError::ProviderFailed);
                }
                state
                    .started_tool_calls
                    .insert(call_id.clone(), tool_id.clone());
                tool_argument_bytes.insert(call_id.clone(), 0);
                state.tool_call_order.push(call_id.clone());
            }
            ProviderEvent::ToolArgumentsDelta { call_id, delta } => {
                let Some(total) = tool_argument_bytes.get_mut(call_id) else {
                    return Err(AiError::ProviderFailed);
                };
                *total = total
                    .checked_add(delta.len())
                    .ok_or(AiError::ProviderFailed)?;
                if *total > self.limits.maximum_event_bytes {
                    return Err(AiError::ProviderFailed);
                }
            }
            ProviderEvent::ToolCallCompleted { call_id, arguments } => {
                let Some(tool_id) = state.started_tool_calls.get(call_id) else {
                    return Err(AiError::ProviderFailed);
                };
                if state.completed_tool_calls.contains_key(call_id) {
                    return Err(AiError::ProviderFailed);
                }
                let Some(offer) = context.offered_tools.get(tool_id) else {
                    return Err(AiError::ProviderFailed);
                };
                let validator = offer.validator().map_err(|_| AiError::ProviderFailed)?;
                let definition = offer.definition();
                if !validator.is_valid(arguments) {
                    let rejected = if let Some(responder) = context.dynamic_responder {
                        responder
                            .has_persisted_schema_rejection(call_id, tool_id, arguments)
                            .await
                    } else {
                        false
                    };
                    if !rejected {
                        return Err(AiError::ProviderFailed);
                    }
                }
                state.completed_tool_calls.insert(
                    call_id.clone(),
                    AiProviderToolCall {
                        call_id: call_id.clone(),
                        tool_id: crate::AiToolId::parse(tool_id.clone())
                            .map_err(|_| AiError::ProviderFailed)?,
                        provider_name: definition.provider_name.clone(),
                        tool_fingerprint: definition.fingerprint.clone(),
                        arguments: arguments.clone(),
                    },
                );
            }
            ProviderEvent::BuiltinToolStarted { call_id, kind } => {
                if !valid_provider_call_id(call_id)
                    || !context.offered_builtin_kinds.contains(kind.as_str())
                    || state.started_tool_calls.contains_key(call_id)
                    || state.started_builtin_calls.contains_key(call_id)
                    || state.started_builtin_calls.len()
                        >= context.maximum_normalized_builtin_tool_calls
                {
                    return Err(AiError::ProviderFailed);
                }
                state
                    .started_builtin_calls
                    .insert(call_id.clone(), kind.clone());
            }
            ProviderEvent::BuiltinToolCompleted { call_id, .. }
                if !state.started_builtin_calls.contains_key(call_id)
                    || !state.completed_builtin_calls.insert(call_id.clone()) =>
            {
                return Err(AiError::ProviderFailed);
            }
            _ => {}
        }
        Ok(())
    }
}
