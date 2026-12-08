//! `OrmAiConsequentialToolCallService` definition, request preparation, approval staging, and recovery.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_runs::PreparedToolCallStart;
use crate::orm_support::map_orm;
use crate::persistence::{AiRunCheckpointRecord, AiSessionRecord};
use crate::{
    AiApprovalBinding, AiApprovalId, AiApprovalRule, AiCanonicalActionPreview,
    AiEgressDecisionAudit, AiError, AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState,
    AiRuntime, AiToolCallId, GraphqlInvocationContext, OrmAiApprovalService, OrmAiRunService,
    ToolMaturity,
};

use super::application::OrmAiApplicationToolCallService;
use super::support::{
    build_approval_binding, build_tool_request, canonical_json_hash, protection_context,
    provider_call_key, risk_value, validate_approval_descriptor, validate_provider_binding,
    validate_session_binding,
};
use super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallLimits, AiCanonicalActionPreviewBuilder,
    AiConsequentialToolCallOutcome, AiRequestedConsequentialToolCall,
};

/// ORM-backed supervised mutation lifecycle around exact one-shot approvals.
///
/// The service deliberately separates model-visible discovery, preview and
/// approval staging, atomic consumption, fresh resolver authorization, and
/// result egress. It never executes model-authored GraphQL or treats approval
/// as a replacement for current application authorization.
pub struct OrmAiConsequentialToolCallService {
    pub(super) application_tools: OrmAiApplicationToolCallService,
    pub(super) approval_service: OrmAiApprovalService,
    pub(super) preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
    pub(super) provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
}

pub(super) struct PreparedConsequentialRequest {
    pub(super) call: PreparedToolCallStart,
    pub(super) binding: AiApprovalBinding,
    pub(super) preview: AiCanonicalActionPreview,
    pub(super) policy: crate::AiContentProtectionPolicy,
    pub(super) context: AiApplicationToolCallContext,
    pub(super) tool_maturity: ToolMaturity,
}

impl OrmAiConsequentialToolCallService {
    pub(crate) fn application_tools(&self) -> &OrmAiApplicationToolCallService {
        &self.application_tools
    }

    /// Creates a supervised consequential tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        approval_service: OrmAiApprovalService,
        preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            application_tools: OrmAiApplicationToolCallService::new(
                run_service,
                runtime,
                egress_audit,
                clock,
                limits,
            ),
            approval_service,
            preview_builder,
            provider_session_service: None,
        }
    }

    /// Enables exact retained-session parking across approval waits.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Stages one exact provider-requested supervised application mutation and
    /// parks the run for human approval.
    ///
    /// The service rehydrates current access, validates exact provider/catalog
    /// binding, preauthorizes current host tool policy, asks trusted host code
    /// for a canonical version-bound preview, protects the arguments, creates
    /// the fenced tool row, and binds an expiring one-shot approval. No domain
    /// mutation executes in this method.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/fence/session binding, a disabled or
    /// non-supervised descriptor, malformed/oversized arguments, current
    /// access or tool-policy denial, incomplete preview, unavailable content
    /// protection, invalid expiry, or persistence ambiguity. For a retained
    /// continuation the approval, protected `approval_wait_parked` checkpoint,
    /// nonterminal source-attempt outcome and ordinary lease release commit in
    /// one transaction. If staging fails before that transaction, no
    /// application side effect has occurred and the exact provider binding is
    /// sent through the existing cleanup boundary.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let id = AiToolCallId::new();
        let prepared = self
            .prepare_consequential_request(lease, provider_result, context, id)
            .await?;
        let active_lease = self
            .application_tools
            .run_service
            .begin_tool_call(lease, prepared.call)
            .await?;
        self.request_prepared_approval_inner(
            &active_lease,
            provider_result,
            id,
            prepared.binding,
            prepared.preview,
            expires_at,
            recent_mfa_required,
            false,
        )
        .await
    }

    pub(super) async fn prepare_consequential_request(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        id: AiToolCallId,
    ) -> Result<PreparedConsequentialRequest, AiError> {
        validate_provider_binding(&self.application_tools, lease, provider_result, &context)?;
        if provider_result.provider_session_claim().is_some()
            && self.provider_session_service.is_none()
        {
            return Err(AiError::RuntimeNotReady);
        }
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.application_tools.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }
        let session = AiSessionRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let current = crate::orm_support::heap_future(|| {
            self.application_tools.current_access(lease, &context.scope)
        })
        .await?;
        let policy = crate::orm_support::heap_future(|| {
            self.application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(current.principal(), &context.scope)
        })
        .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let idempotency_key = None;
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: None,
        };
        let (descriptor, request, preauthorization, binding_fingerprint) = if let Some(descriptor) =
            self.application_tools
                .runtime
                .tool_catalog()
                .descriptor(provider_call.tool_id())
                .cloned()
        {
            validate_approval_descriptor(&descriptor, provider_call.tool_fingerprint())?;
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                provider_call.arguments().clone(),
                &context,
                None,
            )?;
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools.runtime.preauthorize_tool(
                    lease.principal_reference(),
                    &descriptor.id,
                    &request,
                )
            })
            .await?;
            let fingerprint = descriptor.fingerprint.clone();
            (descriptor, request, preauthorization, fingerprint)
        } else {
            let prepared = self.application_tools.runtime.prepare_mutation_capability(
                provider_call.tool_id(),
                provider_call.tool_fingerprint(),
                provider_call.arguments().clone(),
                invocation,
            )?;
            if prepared.execution_policy()
                != graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
            {
                return Err(AiError::Forbidden);
            }
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
            })
            .await?;
            let descriptor = prepared.descriptor().clone();
            let request = prepared.request().clone();
            (
                descriptor,
                request,
                preauthorization,
                provider_call.tool_fingerprint().to_owned(),
            )
        };
        if preauthorization.approval_requirement() != AiApprovalRule::OneShot {
            return Err(AiError::Forbidden);
        }
        let preview = crate::orm_support::heap_future(|| {
            self.preview_builder
                .build_preview(preauthorization.principal(), &descriptor, &request)
        })
        .await?;
        let binding = build_approval_binding(
            lease,
            id,
            &descriptor,
            &binding_fingerprint,
            &argument_hash,
            &context.scope,
            context.delegation_reference.clone(),
            &preauthorization,
            &preview,
        )?;
        let protected_arguments = crate::orm_support::heap_future(|| {
            self.application_tools.protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
        })
        .await?;
        let provenance = if self
            .application_tools
            .runtime
            .tool_catalog()
            .descriptor(provider_call.tool_id())
            .is_some()
        {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let provenance = crate::orm_support::heap_future(|| {
            self.application_tools
                .bind_original_provider_cursor(lease, provenance)
        })
        .await?;
        self.application_tools
            .runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;
        let call = PreparedToolCallStart {
            execution_provenance: provenance,
            native_preflight_refusal: None,
            id: id.0,
            provider_call_key,
            provider_call_id: provider_call.call_id().to_owned(),
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            provider_model: provider_result.provider_model().to_owned(),
            provider_response_id: provider_result.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider_result.budget_reservation_id().0,
            provider_turn_index: i64::from(context.provider_turn_index),
            tool_call_index: i64::try_from(context.tool_call_index)
                .map_err(|_| AiError::InvalidInput("tool call index is invalid".to_owned()))?,
            tool_id: descriptor.id.as_str().to_owned(),
            tool_fingerprint: binding_fingerprint,
            protected_arguments,
            argument_hash,
            risk: risk_value(descriptor.risk).to_owned(),
            idempotency_key,
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            started_event: None,
            expected_owner_principal_kind: session.owner_principal_kind,
            expected_owner_subject: session.owner_subject,
            expected_scope_kind: context.scope.kind.clone(),
            expected_scope_id: context.scope.id.clone(),
            expected_tenant_id: context.scope.tenant_id.clone(),
        };
        Ok(PreparedConsequentialRequest {
            call,
            binding,
            preview,
            policy,
            context,
            tool_maturity: descriptor.maturity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn request_prepared_approval_inner(
        &self,
        active_lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        id: AiToolCallId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
        native: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let approval_id = AiApprovalId::new();
        let park_request = if let (Some(_), Some(_)) = (
            &self.provider_session_service,
            provider_result.provider_session_claim(),
        ) {
            let request = async {
                let checkpoint_id = active_lease
                    .latest_checkpoint_id()
                    .ok_or(AiError::Conflict)?;
                let checkpoint = AiRunCheckpointRecord::find_by_id(
                    self.application_tools.run_service.custody_database(),
                    &checkpoint_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
                if native {
                    provider_result.native_provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                } else {
                    provider_result.provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                }
            }
            .await;
            match request {
                Ok(request) => Some(request),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            None,
                            None,
                            "provider_session_approval_request_invalid",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let parked = if let (Some(service), Some(request)) =
            (&self.provider_session_service, park_request.as_ref())
        {
            match service.park_for_wait(active_lease, request.clone()).await {
                Ok(parked) => Some(parked),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            Some(request),
                            None,
                            "provider_session_approval_park_ambiguous",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let cancelled = match crate::orm_support::heap_future(|| {
            self.application_tools
                .run_service
                .cancellation(active_lease)
        })
        .await
        {
            Ok(cancelled) => cancelled.is_some(),
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_cancellation_unknown",
                        error,
                    )
                })
                .await;
            }
        };
        if cancelled {
            // Owner cancellation has already atomically terminalized the run,
            // active tool call, session stream and inbox stream. No resolver
            // side effect has occurred; only the retained provider cursor
            // needs exact quarantine before returning the stale-fence result.
            crate::orm_support::heap_future(|| {
                self.cleanup_approval_handoff(
                    provider_result,
                    park_request.as_ref(),
                    parked.as_ref(),
                    "provider_session_approval_wait_cancelled",
                )
            })
            .await;
            return Err(AiError::Conflict);
        }
        let requested = if native {
            let parked = parked.as_ref().ok_or(AiError::Conflict)?;
            crate::orm_support::heap_future(|| {
                self.approval_service
                    .request_prepared_native_approval_with_id(
                        active_lease,
                        approval_id,
                        binding,
                        preview,
                        expires_at,
                        recent_mfa_required,
                        parked,
                        id,
                    )
            })
            .await
        } else if let Some(parked) = parked.as_ref() {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_parked_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                    parked,
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                )
            })
            .await
        };
        let requested = match requested {
            Ok(requested) => requested,
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_staging_failed",
                        error,
                    )
                })
                .await;
            }
        };
        if let (Some(service), Some(parked)) = (&self.provider_session_service, parked.as_ref()) {
            // This confirmation is repairable from the exact durable approval
            // graph if the process stops after the waiting transaction wins.
            // The unconfirmed parked row and exact WaitingApproval graph are
            // durable. Restore reconciliation can confirm this exact pair
            // without replaying the provider call if this best-effort call is
            // ambiguous.
            let _ = service.confirm_parked_wait(parked).await;
        }
        Ok(AiRequestedConsequentialToolCall {
            tool_call_id: id,
            approval_id: requested.approval_id(),
            lease: requested.into_lease(),
        })
    }

    async fn cleanup_approval_handoff(
        &self,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
    ) {
        let Some(service) = &self.provider_session_service else {
            return;
        };
        if let Some(parked) = parked {
            let _ = service
                .require_parked_wait_cleanup(parked, reason_code)
                .await;
        } else if let Some(request) = request {
            let _ = service
                .require_wait_handoff_cleanup(request, reason_code)
                .await;
        } else if let Some(claim) = provider_result.provider_session_claim() {
            let _ = service.require_cleanup(claim, reason_code).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn converge_approval_staging_failure(
        &self,
        active_lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
        original: AiError,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        self.cleanup_approval_handoff(provider_result, request, parked, reason_code)
            .await;
        match self
            .mark_consequential_recovery(
                active_lease,
                tool_call_id,
                provider_result.provider_response_id().map(str::to_owned),
            )
            .await
        {
            Ok(_) => Err(AiError::Conflict),
            Err(_) => Err(original),
        }
    }

    pub(super) async fn mark_consequential_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.application_tools
            .run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "consequential_tool_uncertain",
                    Some("consequential_tool_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}
