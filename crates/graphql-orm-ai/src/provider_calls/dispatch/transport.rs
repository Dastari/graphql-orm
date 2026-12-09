//! Single-dispatch request assembly, compaction admission, provider transport, and uncertain boundary.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use tokio::sync::Mutex;

use super::super::dynamic_tools::{AiProviderDynamicToolExecution, DynamicToolResponder};
use super::super::executor::{AiProviderCallExecutor, classify_unstarted_provider_error};
use super::super::plan::AiProviderCallPlan;
use super::super::tool_media::{ordinary_attachment_bytes, ordinary_attachment_count};
use super::preflight::PreflightExecution;
use crate::orm_support::heap_future;
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetReservation, AiEgressCapability,
    AiEgressManifest, AiError, AiRunLease, AiScope, ModelBuiltinTool, ModelContinuation,
    ModelRequest, ProviderDynamicToolResponder, ProviderError, ProviderKind,
    ProviderRequestContext,
};

pub(super) struct DispatchedProviderTurn {
    pub(super) stream: crate::ProviderEventStream,
    pub(super) lease: AiRunLease,
    pub(super) reservation: AiBudgetReservation,
    pub(super) historical_image_units: u64,
    pub(super) provider_kind: ProviderKind,
    pub(super) provider_model: String,
    pub(super) budget_scope: AiScope,
    pub(super) pricing_policy_version: String,
    pub(super) correlation_id: String,
    pub(super) offered_builtin_kinds: BTreeSet<&'static str>,
    pub(super) maximum_normalized_builtin_tool_calls: usize,
    pub(super) request_snapshot: ModelRequest,
    pub(super) model_inference_manifest: AiEgressManifest,
    pub(super) previous_response_id: Option<String>,
    pub(super) previous_continuation_reference: Option<String>,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(super) offered_tools: BTreeMap<String, crate::provider::ModelToolOffer>,
    pub(super) dynamic_responder: Option<Arc<DynamicToolResponder>>,
    pub(super) static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    pub(super) provider_retains_responses: bool,
}

impl AiProviderCallExecutor {
    pub(super) async fn dispatch_provider_turn(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        preflight: PreflightExecution,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
        native_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
    ) -> Result<DispatchedProviderTurn, AiError> {
        let PreflightExecution {
            lease,
            reservation,
            mut context,
            current,
            historical_image_units,
            historical_image_bytes,
        } = preflight;

        let provider_model = plan.request.model.clone();
        let budget_scope = plan.budget.scope.clone();
        let pricing_policy_version = plan.budget.pricing_policy_version.clone();
        let correlation_id = plan.correlation_id.clone();
        let provider_kind = plan.provider_kind.clone();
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
        let allows_native_control = plan.allows_native_control();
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
                provider_kind: provider_kind.clone(),
                provider_model: provider_model.clone(),
                budget_reservation_id: reservation.id(),
                previous_response_id: previous_response_id.clone(),
                previous_continuation_reference: previous_continuation_reference.clone(),
                request_snapshot: request_snapshot.clone(),
                model_inference_manifest: model_inference_manifest.clone(),
                maximum_tool_calls: self.limits.maximum_tool_calls,
                allows_native_control,
                provider_session_claim: native_session_claim,
                callbacks: Mutex::new(()),
                calls: Mutex::new(Vec::new()),
                results: Mutex::new(Vec::new()),
                schema_rejections: Mutex::new(BTreeSet::new()),
            })
        });
        let static_offering_reset_receipt = plan.static_offering_reset_receipt;
        // The single dispatch step. Every path that sends a provider request
        // from this executor passes here: a first call, a retry, a tool
        // continuation, a resumed or recovered run, streaming, dynamic tools
        // and provider sessions. The plan holds handles; each one is resolved
        // now, through the host hook, for the principal rehydrated above. The
        // resolved value is not `Clone`, is moved into the adapter and is
        // dropped when the call ends, so no earlier resolution can be sent.
        let dispatch_request = heap_future(|| {
            self.runtime
                .resolve_dispatch_request(current.principal(), &budget_scope, plan.request)
        })
        .await;
        if model_inference_manifest.purpose == crate::provider::CONTEXT_COMPACTION_PURPOSE {
            self.admit_compaction_dispatch(
                &lease,
                &reservation,
                &current,
                &model_inference_manifest,
                dispatch_request.request(),
                &mut context,
            )
            .await?;
        }
        // Read from the same registered provider that sends the request: the
        // OpenAI adapter sends `store` equal to this declaration.
        let provider_retains_responses = self
            .runtime
            .provider_capabilities(&provider_kind)
            .is_some_and(|capabilities| capabilities.provider_retained_continuation);
        let dispatch = if let Some(responder) = &dynamic_responder {
            let responder: Arc<dyn ProviderDynamicToolResponder> = responder.clone();
            heap_future(|| {
                self.runtime.dispatch_provider_request_with_dynamic_tools(
                    &provider_kind,
                    dispatch_request,
                    context,
                    responder,
                )
            })
            .await
        } else {
            heap_future(|| {
                self.runtime
                    .dispatch_provider_request(&provider_kind, dispatch_request, context)
            })
            .await
        };
        let stream = match dispatch {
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

        Ok(DispatchedProviderTurn {
            stream,
            lease,
            reservation,
            historical_image_units,
            provider_kind,
            provider_model,
            budget_scope,
            pricing_policy_version,
            correlation_id,
            offered_builtin_kinds,
            maximum_normalized_builtin_tool_calls,
            request_snapshot,
            model_inference_manifest,
            previous_response_id,
            previous_continuation_reference,
            replay_tool_transfers,
            offered_tools,
            dynamic_responder,
            static_offering_reset_receipt,
            provider_retains_responses,
        })
    }

    async fn admit_compaction_dispatch(
        &self,
        lease: &AiRunLease,
        reservation: &AiBudgetReservation,
        current: &ResolvedPrincipal,
        model_inference_manifest: &AiEgressManifest,
        request: &ModelRequest,
        context: &mut ProviderRequestContext,
    ) -> Result<(), AiError> {
        let admission = async {
            let reader = self
                .compaction_selection
                .as_ref()
                .ok_or(AiError::SessionExecutionUnavailable)?;
            let selection = reader.selection_for_run(lease).await?;
            let provider = crate::orm_support::heap_future(|| {
                self.runtime.admit_context_compaction(
                    current.principal(),
                    &selection,
                    model_inference_manifest,
                    request,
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
            crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation)).await?;
            return Err(AiError::PreTransportProviderFailed);
        };
        context.set_compaction_admission(admission);
        Ok(())
    }
}
