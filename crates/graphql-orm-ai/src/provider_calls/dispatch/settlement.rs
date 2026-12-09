//! Post-stream completeness verification, dynamic-tool reconciliation, usage settlement, and budget commit.

use std::collections::BTreeMap;

use super::super::dynamic_tools::{AiProviderDynamicToolOutcome, DynamicToolResponder};
use super::super::executor::AiProviderCallExecutor;
use super::super::result::{AiProviderCallResult, AiProviderToolCall};
use super::super::usage::{AiProviderBuiltinUsage, AiProviderUsageObservation};
use super::stream::NormalizedProviderStream;
use super::transport::DispatchedProviderTurn;
use crate::orm_support::heap_future;
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiError, AiNativeToolControlReceipt,
    AiPersistedApplicationToolCall, AiProviderFailureCategory, ModelContinuationMode,
    ModelInputBlock, ProviderEvent,
};

impl AiProviderCallExecutor {
    pub(super) async fn settle_provider_turn(
        &self,
        turn: DispatchedProviderTurn,
        stream: NormalizedProviderStream,
    ) -> Result<AiProviderCallResult, AiError> {
        let DispatchedProviderTurn {
            lease,
            reservation,
            historical_image_units,
            provider_kind,
            provider_model,
            budget_scope,
            pricing_policy_version,
            request_snapshot,
            model_inference_manifest,
            previous_response_id,
            previous_continuation_reference,
            replay_tool_transfers,
            dynamic_responder,
            static_offering_reset_receipt,
            provider_retains_responses,
            ..
        } = turn;
        let NormalizedProviderStream {
            events,
            usage,
            provider_response_id,
            completed,
            started_tool_calls,
            mut completed_tool_calls,
            tool_call_order,
            started_builtin_calls,
            completed_builtin_calls,
            stateless_native_item_rejected,
        } = stream;

        let Some((input_tokens, output_tokens, cached_input_tokens)) = usage else {
            return Err(AiError::ProviderFailed);
        };
        if !completed {
            return Err(AiError::ProviderFailed);
        }
        if started_tool_calls.len() != completed_tool_calls.len() {
            return Err(AiError::ProviderFailed);
        }
        if started_builtin_calls.len() != completed_builtin_calls.len() {
            return Err(AiError::ProviderFailed);
        }
        if stateless_native_item_rejected
            && (request_snapshot.continuation_mode != ModelContinuationMode::StatelessReplay
                || provider_response_id.is_some()
                || events.iter().any(|event| {
                    !matches!(
                        event,
                        ProviderEvent::ResponseStarted { response_id: None }
                            | ProviderEvent::ReasoningSummaryDelta { .. }
                            | ProviderEvent::Usage { .. }
                            | ProviderEvent::ResponseCompleted { response_id: None }
                    )
                }))
        {
            self.record_provider_failure(AiProviderFailureCategory::ProtocolViolation);
            return Err(AiError::ProviderFailed);
        }
        let mut builtin_usage = AiProviderBuiltinUsage::default();
        for (call_id, kind) in &started_builtin_calls {
            if !completed_builtin_calls.contains(call_id) {
                return Err(AiError::ProviderFailed);
            }
            builtin_usage.record(kind)?;
        }
        let mut tool_calls = Vec::with_capacity(tool_call_order.len());
        for call_id in tool_call_order {
            tool_calls.push(
                completed_tool_calls
                    .remove(&call_id)
                    .ok_or(AiError::ProviderFailed)?,
            );
        }
        let (interactive_tool_results, native_control_receipts) =
            if let Some(responder) = &dynamic_responder {
                reconcile_dynamic_tool_outcomes(responder, &tool_calls).await?
            } else {
                (Vec::new(), Vec::new())
            };
        if (request_snapshot.continuation_mode == ModelContinuationMode::StatelessReplay
            && provider_response_id.is_some())
            || (request_snapshot.continuation_mode == ModelContinuationMode::ProviderRetained
                && !tool_calls.is_empty()
                && provider_response_id.is_none())
        {
            return Err(AiError::ProviderFailed);
        }

        let observation = AiProviderUsageObservation {
            scope: budget_scope,
            provider_kind: provider_kind.clone(),
            model: provider_model.clone(),
            pricing_policy_version,
            input_tokens,
            output_tokens,
            cached_input_tokens,
            builtin_usage,
            tool_result_image_units: match &dynamic_responder {
                Some(responder) => *responder.disclosed_image_units.lock().await,
                None => historical_image_units,
            },
        };
        let actual =
            crate::orm_support::heap_future(|| self.usage_accounting.settle(&observation)).await?;
        if actual.input_tokens != input_tokens
            || actual.output_tokens != output_tokens
            || actual.runs != 1
            || actual.image_units < observation.tool_result_image_units()
        {
            return Err(AiError::ProviderFailed);
        }
        let current = heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await?;
        crate::orm_support::heap_future(|| {
            self.budget_service.reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: Some(actual),
                    cached_input_tokens: Some(cached_input_tokens),
                    outcome: AiBudgetReconciliationOutcome::Commit,
                },
            )
        })
        .await?;

        if stateless_native_item_rejected {
            return Err(AiError::StatelessNativeItemRejected);
        }

        Ok(AiProviderCallResult {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind,
            provider_model,
            events,
            usage: actual,
            cached_input_tokens,
            builtin_usage,
            provider_response_id,
            budget_reservation_id: reservation.id(),
            previous_response_id,
            previous_continuation_reference,
            tool_calls,
            request_snapshot,
            model_inference_manifest,
            replay_tool_transfers,
            interactive_tool_results,
            native_control_receipts,
            provider_session_claim: None,
            static_offering_reset_receipt,
            provider_retains_responses,
        })
    }
}

async fn reconcile_dynamic_tool_outcomes(
    responder: &DynamicToolResponder,
    tool_calls: &[AiProviderToolCall],
) -> Result<
    (
        Vec<AiPersistedApplicationToolCall>,
        Vec<AiNativeToolControlReceipt>,
    ),
    AiError,
> {
    let outcomes = responder.results().await;
    if outcomes.len() != tool_calls.len() {
        return Err(AiError::ProviderFailed);
    }
    let mut applications = Vec::new();
    let mut controls = Vec::new();
    let mut outcomes_by_call = BTreeMap::new();
    for outcome in outcomes {
        let Some(ModelInputBlock::ToolResult { call_id, .. }) = outcome.model_input() else {
            return Err(AiError::ProviderFailed);
        };
        if outcomes_by_call.insert(call_id.clone(), outcome).is_some() {
            return Err(AiError::ProviderFailed);
        }
    }
    for call in tool_calls {
        let outcome = outcomes_by_call
            .remove(call.call_id())
            .ok_or(AiError::ProviderFailed)?;
        if !matches!(
            outcome.model_input(),
            Some(ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                ..
            }) if call_id == call.call_id() && tool_id == call.tool_id().as_str()
        ) {
            return Err(AiError::ProviderFailed);
        }
        match outcome {
            AiProviderDynamicToolOutcome::Application(result) => applications.push(*result),
            AiProviderDynamicToolOutcome::NativeControl(receipt) => controls.push(*receipt),
        }
    }
    Ok((applications, controls))
}
