//! Active provider turn execution, stream normalization, and live persistence.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt;
use tokio::sync::Mutex;

use super::dynamic_tools::{
    AiProviderDynamicToolExecution, AiProviderDynamicToolOutcome, DynamicToolResponder,
};
use super::executor::{
    AiProviderCallExecutor, classify_unstarted_provider_error, valid_provider_call_id,
};
use super::limits::AiProviderCallLimits;
use super::plan::AiProviderCallPlan;
use super::result::{AiProviderCallResult, AiProviderToolCall};
use super::tool_media::{ordinary_attachment_bytes, ordinary_attachment_count};
use super::tool_source_delivery::ToolSourceDelivery;
use super::usage::{AiProviderBuiltinUsage, AiProviderUsageObservation};
use crate::orm_support::heap_future;
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetReservationId,
    AiEgressCapability, AiError, AiLiveDeltaBatch, AiLiveDeltaCoalescer,
    AiLiveDeltaPersistenceContext, AiProviderActivity, AiProviderActivityCoalescer,
    AiProviderFailureCategory, AiRunLease, AiRunState, AiScope, AiSessionAction, ModelBuiltinTool,
    ModelContinuation, ModelContinuationMode, ModelInputBlock, ProviderDynamicToolResponder,
    ProviderError, ProviderEvent, ProviderKind,
};

// Await this inside select! alongside the provider, never in a selected branch.
// The provider can own the lease while awaiting an inline tool. Selecting only
// the timer and subsequently waiting for the lease would stop polling its owner.
pub(super) async fn lease_after_delay(
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> tokio::sync::MutexGuard<'_, AiRunLease> {
    tokio::time::sleep(delay).await;
    lease.lock().await
}

pub(super) enum LiveProviderPoll {
    Event(Option<Result<ProviderEvent, ProviderError>>),
    Flush(Box<AiRunLease>),
}

pub(super) async fn next_live_provider_event(
    stream: &mut crate::ProviderEventStream,
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> LiveProviderPoll {
    tokio::select! {
        event = stream.next() => LiveProviderPoll::Event(event),
        guard = lease_after_delay(lease, delay) => LiveProviderPoll::Flush(Box::new(guard.clone())),
    }
}

// Transport fragment boundaries carry no semantic identity. Compact only
// adjacent matching deltas, never lifecycle events or distinct tool calls.
// Track the last serialized size so appending tiny fragments stays linear in
// incoming bytes instead of repeatedly serializing the growing retained text.
pub(super) fn retain_provider_event(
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

impl AiProviderCallExecutor {
    pub(super) async fn execute_inner(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        mut plan: AiProviderCallPlan,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
        provider_session: Option<crate::AiOpenedProviderSession>,
        native_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
        historical_image_units: u64,
    ) -> Result<AiProviderCallResult, AiError> {
        if let Some(offering) = &plan.capability_offering {
            offering
                .validate()
                .map_err(classify_unstarted_provider_error)?;
        }
        // Everything this call clones, snapshots, hashes or returns is built
        // from handles. Resolved reference data exists only in the dispatch
        // value built immediately before transport, below.
        crate::withhold_request_entity_references(&mut plan.request);
        // Without a bound retained session the whole surface may travel with this turn, so a
        // per-turn-share admission is refused here, before any reservation or transport.
        if plan.frozen_tool_surface_admission
            && (provider_session.is_none()
                || !self
                    .runtime
                    .provider_freezes_session_tool_surface(&plan.provider_kind))
        {
            return Err(AiError::PreTransportBudgetDenied);
        }
        let lease = lease_state.lock().await.clone();
        if let Some(context) = &plan.task_context {
            self.tool_result_source_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)
                .map_err(classify_unstarted_provider_error)?
                .validate_task_continuation_context(&lease, &plan.budget.scope, context)
                .await
                .map_err(classify_unstarted_provider_error)?;
        }
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), &lease)
            || lease.state() != AiRunState::Running
            || plan.budget.session_id != lease.session_id()
            || plan.budget.run_id != lease.run_id()
            || plan.budget.attempt_id != lease.attempt_id()
            || plan.budget.lease_generation != lease.lease_generation()
            || plan
                .request
                .maximum_builtin_tool_calls
                .is_some_and(|calls| calls > self.limits.maximum_builtin_tool_calls as u64)
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }

        let principal = heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        .map_err(classify_unstarted_provider_error)?;
        let scope_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                principal.principal(),
                &plan.budget.scope,
                AiSessionAction::Write,
            )
        })
        .await;
        let session_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
        })
        .await;
        if !scope_access.is_allowed() || !session_access.is_allowed() {
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }

        let reservation = match crate::orm_support::heap_future(|| {
            self.budget_service.reserve(&principal, plan.budget.clone())
        })
        .await
        {
            Ok(reservation) => reservation,
            Err(AiError::BudgetDenied) => return Err(AiError::PreTransportBudgetDenied),
            Err(error) => return Err(error),
        };
        let authorized_budget = match reservation.authorize_provider_call_with_reasoning_effort(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            &plan.provider_kind,
            &plan.request.model,
            plan.request.reasoning_effort,
            plan.request.maximum_output_tokens.unwrap_or(0),
            plan.request.maximum_builtin_tool_calls(),
            self.clock.now(),
        ) {
            Ok(authorized) => authorized,
            Err(_) => {
                // The reservation exists but nothing was dispatched, so this is
                // a provable release rather than capacity that would sit in the
                // reserved column until its policy period rolled.
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportBudgetDenied);
            }
        };

        let (mut context, historical_image_bytes, effective_transfers) = match heap_future(|| {
            self.authorize_and_audit_transfers(
                &lease,
                &plan,
                authorized_budget,
                native_session_claim.as_ref(),
            )
        })
        .await
        {
            Ok(context) => context,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };

        plan.transfers = effective_transfers;
        // A fresh cursor has no old history rows, but the exact retained native outcome
        // can still disclose its current authorized pixels. Allocation and settlement use
        // the actual admitted typed transport, never just the old-cursor preflight count.
        let actual_image_units = u64::try_from(context.retained_tool_result_images().len())
            .map_err(|_| AiError::EgressDenied)?;
        if actual_image_units < historical_image_units {
            crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                .await?;
            return Err(AiError::PreTransportToolSourceUnavailable);
        }
        let historical_image_units = actual_image_units;

        let mut current = match heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        {
            Ok(current) => current,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };
        if !crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                current.principal(),
                &plan.budget.scope,
                AiSessionAction::Write,
            )
        })
        .await
        .is_allowed()
            || !crate::orm_support::heap_future(|| {
                self.runtime.access_policy().can_access_session(
                    current.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
            })
            .await
            .is_allowed()
        {
            crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                .await?;
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }
        if plan
            .request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        {
            let Some(resolver) = &self.attachment_resolver else {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportProviderFailed);
            };
            let resolved = match heap_future(|| {
                self.resolve_provider_attachments(
                    resolver.as_ref(),
                    &current,
                    &lease,
                    &plan.budget.scope,
                    &plan.request,
                )
            })
            .await
            {
                Ok(resolved) => resolved,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = match context.with_resolved_attachments(&plan.request, resolved) {
                Ok(context) => context,
                Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(
                        AiError::ReauthorizationFailed,
                    ));
                }
            };
            current = match heap_future(|| {
                self.runtime
                    .resolve_current_principal(lease.principal_reference())
            })
            .await
            {
                Ok(current) => current,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            if !crate::orm_support::heap_future(|| {
                self.runtime.access_policy().can_access_scope(
                    current.principal(),
                    &plan.budget.scope,
                    AiSessionAction::Write,
                )
            })
            .await
            .is_allowed()
                || !crate::orm_support::heap_future(|| {
                    self.runtime.access_policy().can_access_session(
                        current.principal(),
                        lease.session_id(),
                        AiSessionAction::Write,
                    )
                })
                .await
                .is_allowed()
            {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(AiError::Forbidden));
            }
        }
        if let Some(provider_session) = provider_session {
            context = match context.with_provider_session(provider_session) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if let Some(receipt) = &plan.static_offering_reset_receipt {
            context = match context.with_static_offering_reset_receipt(receipt.clone()) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if plan.task_context.is_some()
            || plan.transfers.iter().any(|manifest| {
                manifest.sources.iter().any(|source| {
                    source.kind == "application_tool_result" && source.reference.starts_with("v2:")
                })
            })
        {
            let delivery = match self
                .tool_result_source_service
                .as_ref()
                .ok_or(AiError::EgressDenied)
                .and_then(|service| {
                    ToolSourceDelivery::new(
                        service.clone(),
                        lease_state.clone(),
                        &plan.transfers,
                        reservation.reserved().image_units,
                        plan.task_context.clone(),
                    )
                }) {
                Ok(delivery) => delivery,
                Err(error) => {
                    crate::orm_support::heap_future(|| {
                        self.release_unstarted(&lease, &reservation)
                    })
                    .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = context.with_tool_source_delivery(delivery);
        }
        let provider_model = plan.request.model.clone();
        let live_scope = plan.budget.scope.clone();
        let live_correlation_id = plan.correlation_id.clone();
        let live_provider_kind = plan.provider_kind.clone();
        let offered_builtin_kinds = plan
            .request
            .builtin_tools
            .iter()
            .map(|builtin| match builtin {
                ModelBuiltinTool::WebSearch { .. } => "web_search",
                ModelBuiltinTool::FileSearch { .. } => "file_search",
                ModelBuiltinTool::CodeInterpreter => "code_interpreter",
                ModelBuiltinTool::ImageGeneration => "image_generation",
            })
            .collect::<BTreeSet<_>>();
        let maximum_normalized_builtin_tool_calls = plan
            .request
            .maximum_builtin_tool_calls
            .and_then(|calls| usize::try_from(calls).ok())
            .unwrap_or(self.limits.maximum_builtin_tool_calls);
        let request_snapshot = plan.request.clone();
        let model_inference_manifest = match plan
            .transfers
            .iter()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .cloned()
        {
            Some(manifest) => manifest,
            None => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(AiError::EgressDenied));
            }
        };
        let previous_response_id =
            plan.request
                .continuation
                .as_ref()
                .and_then(|continuation| match continuation {
                    ModelContinuation::ProviderResponse { response_id } => {
                        Some(response_id.clone())
                    }
                    ModelContinuation::StatelessConversation { .. } => None,
                });
        let previous_continuation_reference = plan
            .request
            .continuation
            .as_ref()
            .and_then(|continuation| continuation.chain_reference(&plan.request.input));
        let replay_tool_transfers = plan
            .transfers
            .iter()
            .filter(|manifest| manifest.capability == AiEgressCapability::ToolResult)
            .cloned()
            .collect::<Vec<_>>();
        let offered_tools = plan
            .request
            .tools
            .iter()
            .map(|tool| {
                (
                    tool.tool_id.clone(),
                    crate::provider::ModelToolOffer::new(tool.clone()),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let dynamic_responder = dynamic_execution.map(|execution| {
            Arc::new(DynamicToolResponder {
                runtime: self.runtime.clone(),
                maximum_image_units: reservation.reserved().image_units.min(4),
                // Ordinary attachment transport consumes the same finite complete-turn media
                // capacity. Only SDK-derived tool images enter tool-result usage settlement.
                allocated_image_units: Mutex::new(
                    historical_image_units + ordinary_attachment_count(&request_snapshot),
                ),
                allocated_image_bytes: Mutex::new(
                    historical_image_bytes
                        .saturating_add(ordinary_attachment_bytes(&request_snapshot)),
                ),
                disclosed_image_units: Mutex::new(historical_image_units),
                lease: lease_state.clone(),
                execution,
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: plan.provider_kind.clone(),
                provider_model: provider_model.clone(),
                budget_reservation_id: reservation.id(),
                previous_response_id: previous_response_id.clone(),
                previous_continuation_reference: previous_continuation_reference.clone(),
                request_snapshot: request_snapshot.clone(),
                model_inference_manifest: model_inference_manifest.clone(),
                maximum_tool_calls: self.limits.maximum_tool_calls,
                allows_native_control: plan.allows_native_control(),
                provider_session_claim: native_session_claim.clone(),
                callbacks: Mutex::new(()),
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(Vec::new()),
                schema_rejections: Mutex::new(BTreeSet::new()),
            })
        });
        // The single dispatch step. Every path that sends a provider request
        // from this executor passes here: a first call, a retry, a tool
        // continuation, a resumed or recovered run, streaming, dynamic tools
        // and provider sessions. The plan holds handles; each one is resolved
        // now, through the host hook, for the principal rehydrated above. The
        // resolved value is not `Clone`, is moved into the adapter and is
        // dropped when the call ends, so no earlier resolution can be sent.
        let dispatch_request = heap_future(|| {
            self.runtime.resolve_dispatch_request(
                current.principal(),
                &plan.budget.scope,
                plan.request,
            )
        })
        .await;
        if model_inference_manifest.purpose == crate::provider::CONTEXT_COMPACTION_PURPOSE {
            let admission = async {
                let reader = self
                    .compaction_selection
                    .as_ref()
                    .ok_or(AiError::SessionExecutionUnavailable)?;
                let selection = reader.selection_for_run(&lease).await?;
                let provider = crate::orm_support::heap_future(|| {
                    self.runtime.admit_context_compaction(
                        current.principal(),
                        &selection,
                        &model_inference_manifest,
                        dispatch_request.request(),
                    )
                })
                .await?;
                Ok::<_, AiError>(crate::runtime::CompactionDispatchAdmission {
                    provider,
                    reader: reader.clone(),
                    clock: self.clock.clone(),
                    lease: lease.clone(),
                    selection,
                })
            }
            .await;
            let Ok(admission) = admission else {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportProviderFailed);
            };
            context.set_compaction_admission(admission);
        }
        // Read from the same registered provider that sends the request: the
        // OpenAI adapter sends `store` equal to this declaration.
        let provider_retains_responses = self
            .runtime
            .provider_capabilities(&plan.provider_kind)
            .is_some_and(|capabilities| capabilities.provider_retained_continuation);
        let dispatch = if let Some(responder) = &dynamic_responder {
            let responder: Arc<dyn ProviderDynamicToolResponder> = responder.clone();
            heap_future(|| {
                self.runtime.dispatch_provider_request_with_dynamic_tools(
                    &plan.provider_kind,
                    dispatch_request,
                    context,
                    responder,
                )
            })
            .await
        } else {
            heap_future(|| {
                self.runtime.dispatch_provider_request(
                    &plan.provider_kind,
                    dispatch_request,
                    context,
                )
            })
            .await
        };
        let mut stream = match dispatch {
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error) => {
                self.record_provider_error(&error);
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(if matches!(error, ProviderError::ToolSourceUnavailable) {
                    AiError::PreTransportToolSourceUnavailable
                } else {
                    AiError::PreTransportProviderFailed
                });
            }
            crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => {
                let error = self.classify_dispatched_provider_error(&error);
                crate::orm_support::heap_future(|| {
                    self.budget_service.reconcile(
                        &current,
                        AiBudgetReconciliation {
                            reservation_id: reservation.id(),
                            attempt_id: lease.attempt_id(),
                            lease_generation: lease.lease_generation(),
                            actual: None,
                            cached_input_tokens: None,
                            outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                        },
                    )
                })
                .await?;
                return Err(error);
            }
            crate::AiProviderDispatchOutcome::Dispatched(stream) => stream,
        };
        crate::orm_support::heap_future(|| {
            self.budget_service.reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                },
            )
        })
        .await?;
        let mut events = Vec::new();
        let mut last_retained_event_bytes = 0;
        let mut total_bytes = 0usize;
        let mut usage = None;
        let mut provider_response_id = None;
        let mut completed = false;
        let mut started_tool_calls = BTreeMap::new();
        let mut completed_tool_calls = BTreeMap::new();
        let mut tool_call_order = Vec::new();
        let mut tool_argument_bytes = BTreeMap::<String, usize>::new();
        let mut started_builtin_calls = BTreeMap::<String, String>::new();
        let mut completed_builtin_calls = BTreeSet::new();
        let mut reasoning_summary_bytes = 0_u64;
        let mut stateless_native_item_rejected = false;
        let mut live_coalescer = self
            .live_delta_sink
            .as_ref()
            .map(|_| AiLiveDeltaCoalescer::new(self.live_delta_limits));
        let mut activity_coalescer = self
            .provider_activity_sink
            .as_ref()
            .map(|_| AiProviderActivityCoalescer::new(self.live_delta_limits));
        loop {
            let item = if live_coalescer.is_some() || activity_coalescer.is_some() {
                match heap_future(|| {
                    next_live_provider_event(
                        &mut stream,
                        &lease_state,
                        self.live_delta_limits.maximum_delay(),
                    )
                })
                .await
                {
                    LiveProviderPoll::Event(item) => item,
                    LiveProviderPoll::Flush(active_lease) => {
                        if let Some(coalescer) = live_coalescer.as_mut() {
                            let batches = coalescer.flush_due(Instant::now())?;
                            heap_future(|| {
                                self.persist_live_batches(
                                    &active_lease,
                                    &live_scope,
                                    &live_correlation_id,
                                    &live_provider_kind,
                                    &provider_model,
                                    provider_response_id.as_deref(),
                                    reservation.id(),
                                    &batches,
                                )
                            })
                            .await?;
                        }
                        if let Some(coalescer) = activity_coalescer.as_mut() {
                            let activities = coalescer.flush_due(Instant::now())?;
                            heap_future(|| {
                                self.persist_provider_activities(
                                    &active_lease,
                                    &live_scope,
                                    &live_correlation_id,
                                    &live_provider_kind,
                                    &provider_model,
                                    provider_response_id.as_deref(),
                                    reservation.id(),
                                    &activities,
                                )
                            })
                            .await?;
                        }
                        continue;
                    }
                }
            } else {
                stream.next().await
            };
            let Some(item) = item else {
                break;
            };
            if stateless_native_item_rejected {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolViolation);
                return Err(AiError::ProviderFailed);
            }
            let event = match item {
                Ok(event) => event,
                Err(error @ ProviderError::StatelessNativeItemRejected) => {
                    self.record_provider_error(&error);
                    stateless_native_item_rejected = true;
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
                &mut events,
                &mut last_retained_event_bytes,
                &event,
                event_bytes,
                self.limits,
            )
            .inspect_err(|_| {
                self.record_provider_failure(AiProviderFailureCategory::ProtocolFrameLimit);
            })?;
            match &event {
                ProviderEvent::ResponseStarted { response_id }
                | ProviderEvent::ResponseCompleted { response_id } => {
                    if response_id
                        .as_ref()
                        .is_some_and(|value| value.len() > 1_024)
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    if response_id.is_some() {
                        provider_response_id.clone_from(response_id);
                    }
                    if matches!(event, ProviderEvent::ResponseCompleted { .. }) {
                        completed = true;
                    }
                }
                ProviderEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cached_input_tokens,
                } => usage = Some((*input_tokens, *output_tokens, *cached_input_tokens)),
                ProviderEvent::ReasoningSummaryDelta { text } => {
                    let maximum = request_snapshot
                        .reasoning_summary
                        .maximum_bytes()
                        .ok_or(AiError::ProviderFailed)?;
                    reasoning_summary_bytes = reasoning_summary_bytes
                        .checked_add(
                            u64::try_from(text.len()).map_err(|_| AiError::ProviderFailed)?,
                        )
                        .filter(|bytes| *bytes <= maximum)
                        .ok_or(AiError::ProviderFailed)?;
                }
                ProviderEvent::Citation { citation } => {
                    citation.validate().map_err(|_| AiError::ProviderFailed)?;
                }
                ProviderEvent::ToolCallStarted { call_id, tool_id } => {
                    if !valid_provider_call_id(call_id)
                        || !offered_tools.contains_key(tool_id)
                        || started_tool_calls.contains_key(call_id)
                        || started_builtin_calls.contains_key(call_id)
                        || tool_call_order.len() >= self.limits.maximum_tool_calls
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    started_tool_calls.insert(call_id.clone(), tool_id.clone());
                    tool_argument_bytes.insert(call_id.clone(), 0);
                    tool_call_order.push(call_id.clone());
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
                    let Some(tool_id) = started_tool_calls.get(call_id) else {
                        return Err(AiError::ProviderFailed);
                    };
                    if completed_tool_calls.contains_key(call_id) {
                        return Err(AiError::ProviderFailed);
                    }
                    let Some(offer) = offered_tools.get(tool_id) else {
                        return Err(AiError::ProviderFailed);
                    };
                    let validator = offer.validator().map_err(|_| AiError::ProviderFailed)?;
                    let definition = offer.definition();
                    if !validator.is_valid(arguments) {
                        let rejected = if let Some(responder) = &dynamic_responder {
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
                    completed_tool_calls.insert(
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
                        || !offered_builtin_kinds.contains(kind.as_str())
                        || started_tool_calls.contains_key(call_id)
                        || started_builtin_calls.contains_key(call_id)
                        || started_builtin_calls.len() >= maximum_normalized_builtin_tool_calls
                    {
                        return Err(AiError::ProviderFailed);
                    }
                    started_builtin_calls.insert(call_id.clone(), kind.clone());
                }
                ProviderEvent::BuiltinToolCompleted { call_id, .. }
                    if !started_builtin_calls.contains_key(call_id)
                        || !completed_builtin_calls.insert(call_id.clone()) =>
                {
                    return Err(AiError::ProviderFailed);
                }
                _ => {}
            }
            if let Some(coalescer) = live_coalescer.as_mut() {
                let batches = coalescer.push_event(&event, Instant::now())?;
                let active_lease = lease_state.lock().await.clone();
                heap_future(|| {
                    self.persist_live_batches(
                        &active_lease,
                        &live_scope,
                        &live_correlation_id,
                        &live_provider_kind,
                        &provider_model,
                        provider_response_id.as_deref(),
                        reservation.id(),
                        &batches,
                    )
                })
                .await?;
            }
            if let Some(coalescer) = activity_coalescer.as_mut() {
                let activities = coalescer.push_event(&event, Instant::now())?;
                let active_lease = lease_state.lock().await.clone();
                heap_future(|| {
                    self.persist_provider_activities(
                        &active_lease,
                        &live_scope,
                        &live_correlation_id,
                        &live_provider_kind,
                        &provider_model,
                        provider_response_id.as_deref(),
                        reservation.id(),
                        &activities,
                    )
                })
                .await?;
            }
        }
        if let Some(coalescer) = live_coalescer.as_mut() {
            let batches = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                self.persist_live_batches(
                    &active_lease,
                    &live_scope,
                    &live_correlation_id,
                    &live_provider_kind,
                    &provider_model,
                    provider_response_id.as_deref(),
                    reservation.id(),
                    &batches,
                )
            })
            .await?;
        }
        if let Some(coalescer) = activity_coalescer.as_mut() {
            let activities = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                self.persist_provider_activities(
                    &active_lease,
                    &live_scope,
                    &live_correlation_id,
                    &live_provider_kind,
                    &provider_model,
                    provider_response_id.as_deref(),
                    reservation.id(),
                    &activities,
                )
            })
            .await?;
        }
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
        let (interactive_tool_results, native_control_receipts) = if let Some(responder) =
            &dynamic_responder
        {
            let outcomes = responder.results().await;
            if outcomes.len() != tool_calls.len() {
                return Err(AiError::ProviderFailed);
            }
            let mut applications = Vec::new();
            let mut controls = Vec::new();
            let mut outcomes_by_call = BTreeMap::new();
            for outcome in outcomes {
                let Some(ModelInputBlock::ToolResult { call_id, .. }) = outcome.model_input()
                else {
                    return Err(AiError::ProviderFailed);
                };
                if outcomes_by_call.insert(call_id.clone(), outcome).is_some() {
                    return Err(AiError::ProviderFailed);
                }
            }
            for call in &tool_calls {
                let outcome = outcomes_by_call
                    .remove(call.call_id())
                    .ok_or(AiError::ProviderFailed)?;
                if !matches!(outcome.model_input(), Some(ModelInputBlock::ToolResult {call_id, tool_id, ..}) if call_id == call.call_id() && tool_id == call.tool_id().as_str())
                {
                    return Err(AiError::ProviderFailed);
                }
                match outcome {
                    AiProviderDynamicToolOutcome::Application(result) => applications.push(*result),
                    AiProviderDynamicToolOutcome::NativeControl(receipt) => controls.push(*receipt),
                }
            }
            (applications, controls)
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
            scope: plan.budget.scope.clone(),
            provider_kind: plan.provider_kind.clone(),
            model: provider_model.clone(),
            pricing_policy_version: plan.budget.pricing_policy_version,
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
            provider_kind: plan.provider_kind,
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
            static_offering_reset_receipt: plan.static_offering_reset_receipt,
            provider_retains_responses,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_live_batches(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        batches: &[AiLiveDeltaBatch],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.live_delta_sink else {
            return Ok(());
        };
        for batch in batches {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_batch(lease, &context, batch).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist_provider_activities(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        activities: &[AiProviderActivity],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.provider_activity_sink else {
            return Ok(());
        };
        for activity in activities {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_activity(lease, &context, activity).await?;
        }
        Ok(())
    }
}
