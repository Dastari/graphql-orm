//! Direct unapproved read-only and automatic-mutation application tool execution.

use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallFinish, PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiApprovalRule, AiDataSourceRef, AiEgressCapability, AiEgressManifest, AiError,
    AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState, AiSourceTrust, AiToolCallId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, DataClassification,
    GraphqlInvocationContext, ModelInputBlock, ToolGraphqlRequest, ToolMaturity,
};

use super::application::OrmAiApplicationToolCallService;
use super::support::{
    build_tool_request, canonical_json_hash, classification_value, protection_context,
    provider_call_key, risk_value, safe_failure_disclosure_fingerprint, validate_session_binding,
};
#[cfg(test)]
use super::types::AutomaticMutationTestFault;
use super::types::{
    AiApplicationToolCallContext, AiApplicationToolCallState, AiConsequentialToolCallOutcome,
    AiPersistedApplicationToolCall, AiToolResultEgressRoute, ToolExecutionOutcome,
    UnapprovedToolMode,
};

impl OrmAiApplicationToolCallService {
    /// Executes one exact provider-requested, explicitly enabled read query.
    ///
    /// The provider call must originate from a successful exactly bound turn.
    /// Arguments are protected and persisted before execution. The service
    /// rehydrates and checks access, invokes [`AiRuntime::execute_tool`](crate::AiRuntime::execute_tool) (which
    /// rehydrates again and uses ordinary resolver authorization), rechecks
    /// access, obtains and audits an exact tool-result egress decision, and
    /// atomically protects/fences the final row, step, event, and renewed run.
    /// Consequential, proposal, mutation, subscription, approval-required, and
    /// non-idempotent descriptors fail closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale result/lease/context binding, current access
    /// denial, a changed descriptor, malformed/oversized arguments or result,
    /// unavailable protection, a stale fence, or persistence failure. Resolver
    /// and egress/audit denials are returned as durable non-panicking outcomes.
    pub async fn execute_read_only(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let fallback_context = context.clone();
        let fallback_route = route.clone();
        match Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::ReadOnly,
        ))
        .await
        {
            Ok(AiConsequentialToolCallOutcome::Persisted(call)) => Ok(*call),
            Ok(AiConsequentialToolCallOutcome::RecoveryRequired { .. }) => Err(AiError::Conflict),
            Err(error) => {
                let Some(code) = crate::classify_safe_application_tool_error(&error) else {
                    return Err(error);
                };
                self.persist_safe_read_failure(
                    lease,
                    provider_result,
                    fallback_context,
                    fallback_route,
                    code,
                )
                .await
            }
        }
    }

    /// Executes one exact generated mutation classified `Automatic`.
    ///
    /// The service compiles and freshly preauthorizes the closed plan, then
    /// atomically persists the exact capability/plan/fence before invoking the
    /// resolver. Any timeout or uncertain post-checkpoint execution closes the
    /// run as `RecoveryRequired`; automatic mutations are never replayed.
    ///
    /// # Errors
    ///
    /// Returns a safe error before the pre-effect checkpoint for invalid
    /// bindings or authority denial. After that boundary, execution ambiguity
    /// is returned as a durable recovery-required outcome.
    pub async fn execute_automatic_mutation(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::AutomaticMutation,
        ))
        .await
    }

    // Construct the owning effect future in a short-lived frame that returns before polling.
    // Boxing inside an async poll keeps large construction temporaries on the nested stack.
    #[inline(never)]
    fn boxed_unapproved<'a>(
        &'a self,
        lease: &'a AiRunLease,
        provider_result: &'a AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
    ) -> futures::future::BoxFuture<'a, Result<AiConsequentialToolCallOutcome, AiError>> {
        Box::pin(self.execute_unapproved(lease, provider_result, context, route, mode))
    }

    async fn execute_unapproved(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let idempotency_key = matches!(mode, UnapprovedToolMode::ReadOnly)
            .then(|| format!("ai-tool:{provider_call_key}"));
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: idempotency_key.clone(),
        };
        let (descriptor, disclosure_fingerprint, request, generated_query, prepared_mutation) =
            match mode {
                UnapprovedToolMode::ReadOnly => {
                    if let Some(descriptor) = self
                        .runtime
                        .tool_catalog()
                        .descriptor(provider_call.tool_id())
                        .cloned()
                    {
                        let disclosure_fingerprint = self
                            .runtime
                            .tool_catalog()
                            .disclosure_schema(provider_call.tool_id())
                            .map(|schema| schema.fingerprint.clone())
                            .ok_or(AiError::Forbidden)?;
                        if descriptor.fingerprint != provider_call.tool_fingerprint()
                            || descriptor.operation_kind != AiToolOperationKind::Query
                            || descriptor.operation_domain != AiToolOperationDomain::Application
                            || descriptor.maturity != ToolMaturity::ReadOnly
                            || descriptor.risk != AiToolRisk::ReadOnly
                            || descriptor.approval != AiApprovalRule::None
                            || !descriptor.idempotent
                        {
                            return Err(AiError::Forbidden);
                        }
                        let contract = descriptor
                            .graphql_contract
                            .clone()
                            .ok_or(AiError::Forbidden)?;
                        let request = ToolGraphqlRequest {
                            document: descriptor.document.clone(),
                            operation_name: contract.operation_name.clone(),
                            contract,
                            variables: provider_call.arguments().clone(),
                            invocation,
                        };
                        self.runtime
                            .preauthorize_tool(
                                lease.principal_reference(),
                                &descriptor.id,
                                &request,
                            )
                            .await?;
                        (descriptor, disclosure_fingerprint, request, false, None)
                    } else {
                        let compiled = self.runtime.tool_catalog().compile_query_capability(
                            provider_call.tool_id(),
                            provider_call.tool_fingerprint(),
                            provider_call.arguments().clone(),
                        )?;
                        let (descriptor, disclosure, variables) = compiled.into_parts();
                        let contract = descriptor
                            .graphql_contract
                            .clone()
                            .ok_or(AiError::Forbidden)?;
                        let request = ToolGraphqlRequest {
                            document: descriptor.document.clone(),
                            operation_name: contract.operation_name.clone(),
                            contract,
                            variables,
                            invocation,
                        };
                        (
                            descriptor,
                            disclosure.fingerprint.clone(),
                            request,
                            true,
                            None,
                        )
                    }
                }
                UnapprovedToolMode::AutomaticMutation => {
                    if let Some(descriptor) = self
                        .runtime
                        .tool_catalog()
                        .descriptor(provider_call.tool_id())
                        .cloned()
                    {
                        if descriptor.fingerprint != provider_call.tool_fingerprint()
                            || !crate::runtime::is_automatic_application_mutation(&descriptor)
                        {
                            return Err(AiError::Forbidden);
                        }
                        let request = build_tool_request(
                            lease,
                            id,
                            &descriptor,
                            provider_call.arguments().clone(),
                            &context,
                            None,
                        )?;
                        let authorization = self
                            .runtime
                            .preauthorize_tool(
                                lease.principal_reference(),
                                &descriptor.id,
                                &request,
                            )
                            .await?;
                        if authorization.approval_requirement() != AiApprovalRule::None {
                            return Err(AiError::Forbidden);
                        }
                        let disclosure = self
                            .runtime
                            .tool_catalog()
                            .disclosure_schema(&descriptor.id)
                            .ok_or(AiError::Forbidden)?
                            .fingerprint
                            .clone();
                        (descriptor, disclosure, request, false, None)
                    } else {
                        let prepared = self.runtime.prepare_mutation_capability(
                            provider_call.tool_id(),
                            provider_call.tool_fingerprint(),
                            provider_call.arguments().clone(),
                            invocation,
                        )?;
                        if prepared.execution_policy()
                            != graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic
                        {
                            return Err(AiError::Forbidden);
                        }
                        self.runtime
                            .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                            .await?;
                        let descriptor = prepared.descriptor().clone();
                        let disclosure_fingerprint = descriptor
                            .graphql_contract
                            .as_ref()
                            .ok_or(AiError::Forbidden)?
                            .disclosure_schema_fingerprint
                            .clone();
                        let request = prepared.request().clone();
                        (
                            descriptor,
                            disclosure_fingerprint,
                            request,
                            false,
                            Some(prepared),
                        )
                    }
                }
            };
        let provenance = if !generated_query && prepared_mutation.is_none() {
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
        let provenance = self
            .bind_original_provider_cursor(lease, provenance)
            .await?;
        self.runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: provenance.clone(),
                    native_preflight_refusal: None,
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index).map_err(|_| {
                        AiError::InvalidInput("tool call index is invalid".to_owned())
                    })?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    protected_arguments,
                    argument_hash,
                    risk: risk_value(descriptor.risk).to_owned(),
                    idempotency_key: idempotency_key.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;
        let lease = &active_lease;

        if matches!(mode, UnapprovedToolMode::AutomaticMutation) {
            match self.run_service.cancellation(lease).await {
                Ok(Some(_)) => {
                    return self
                        .mark_automatic_recovery(
                            lease,
                            id,
                            provider_result.provider_response_id().map(str::to_owned),
                        )
                        .await;
                }
                Ok(None) => {}
                Err(error) => {
                    return match self
                        .mark_automatic_recovery(
                            lease,
                            id,
                            provider_result.provider_response_id().map(str::to_owned),
                        )
                        .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(_) => Err(error),
                    };
                }
            }
        }

        let provenance = provenance
            .map(|origin| origin.with_effect_execution(lease))
            .transpose()?;
        let (execution, renewed_lease) = Box::pin(self.run_service.run_with_lease_heartbeat(
            lease,
            tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                if generated_query {
                    self.runtime
                        .execute_query_capability(
                            lease.principal_reference(),
                            provider_call.tool_id(),
                            provider_call.tool_fingerprint(),
                            provider_call.arguments().clone(),
                            request.invocation.clone(),
                        )
                        .await
                } else if let Some(prepared) = prepared_mutation {
                    self.runtime
                        .execute_prepared_automatic_mutation(lease.principal_reference(), prepared)
                        .await
                } else {
                    self.runtime
                        .execute_tool_with_provenance(
                            lease.principal_reference(),
                            &descriptor.id,
                            request,
                            provenance.clone(),
                        )
                        .await
                }
            }),
        ))
        .await;
        let execution = execution.unwrap_or(Err(AiError::ToolExecutionFailed));
        let lease = &renewed_lease;
        let ToolExecutionOutcome {
            state,
            model_output,
            classification,
            source_trust,
            authorization_code,
            policy_version,
            authorization_state_digest,
            application_audit_ref,
            failure_code,
        } = match execution {
            Ok(result) => ToolExecutionOutcome {
                state: AiApplicationToolCallState::Completed,
                model_output: result.model_output(),
                classification: result.disclosure().maximum_classification,
                source_trust: AiSourceTrust::ResolverResult,
                authorization_code: "allowed".to_owned(),
                policy_version: Some(result.policy_version().to_owned()),
                authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
                application_audit_ref: result.response().application_audit_ref.clone(),
                failure_code: None,
            },
            Err(ref error)
                if matches!(mode, UnapprovedToolMode::AutomaticMutation)
                    && !matches!(error, AiError::ToolRejectedBeforeExecution(_)) =>
            {
                return self
                    .mark_automatic_recovery(
                        lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await;
            }
            Err(error) => {
                let code = crate::classify_safe_application_tool_error(&error)
                    .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
                ToolExecutionOutcome {
                    state: AiApplicationToolCallState::ExecutionFailed,
                    model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                    classification: DataClassification::Public,
                    source_trust: AiSourceTrust::TrustedRuntime,
                    authorization_code: code.as_str().to_owned(),
                    policy_version: None,
                    authorization_state_digest: None,
                    application_audit_ref: None,
                    failure_code: Some(code),
                }
            }
        };
        let provenance = provenance.map(|origin| {
            match (
                policy_version.as_deref(),
                authorization_state_digest.as_deref(),
            ) {
                (Some(policy), Some(digest)) => origin.with_completed_authorization(policy, digest),
                _ => origin,
            }
        });
        #[cfg(test)]
        if let Err(error) =
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::AfterResolver)
        {
            return match self
                .mark_automatic_recovery(
                    lease,
                    id,
                    provider_result.provider_response_id().map(str::to_owned),
                )
                .await
            {
                Ok(outcome) => Ok(outcome),
                Err(_) => Err(error),
            };
        }
        let finalization: Result<AiConsequentialToolCallOutcome, AiError> = Box::pin(async {
            #[cfg(test)]
            self.inject_automatic_mutation_fault(
                mode,
                AutomaticMutationTestFault::SerializeResult,
            )?;
            let output_bytes =
                serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::BoundResult)?;
            if output_bytes.len() > self.limits.maximum_model_output_bytes {
                return Err(AiError::ToolExecutionFailed);
            }
            let retained = match (&provenance, failure_code) {
                (Some(origin), None)
                    if descriptor.result_media.is_some()
                        || classification >= DataClassification::Restricted =>
                {
                    Some(
                        Box::pin(self.retain_disclosure_source(
                            lease,
                            &descriptor,
                            origin,
                            &context,
                            &policy,
                            &model_output,
                            &disclosure_fingerprint,
                            classification,
                            source_trust,
                        ))
                        .await?,
                    )
                }
                _ => None,
            };
            let retained_context = if retained.is_some() {
                Some(
                    self.reopen_tool_result_source(
                        lease,
                        id,
                        crate::AiToolResultDisclosurePurpose::ToolResult,
                    )
                    .await?,
                )
            } else {
                None
            };
            let outbound_bytes = output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?;

            #[cfg(test)]
            self.inject_automatic_mutation_fault(
                mode,
                AutomaticMutationTestFault::ReauthorizeResult,
            )?;
            self.current_access(lease, &context.scope).await?;
            let manifest = AiEgressManifest {
                provider_profile_id: route.provider_profile_id,
                provider_kind: provider_result.provider_kind().as_str().to_owned(),
                model: provider_result.provider_model().to_owned(),
                destination: route.destination,
                destination_trust: route.destination_trust,
                capability: AiEgressCapability::ToolResult,
                scope: context.scope.clone(),
                session_id: Some(lease.session_id()),
                run_id: Some(lease.run_id()),
                sources: vec![
                    retained_context
                        .as_ref()
                        .map(|source| source.data_source())
                        .unwrap_or_else(|| AiDataSourceRef {
                            kind: "application_tool_result".to_owned(),
                            reference: id.0.to_string(),
                            classification,
                            trust: source_trust,
                        }),
                ],
                estimated_bytes: u64::try_from(outbound_bytes)
                    .map_err(|_| AiError::InvalidInput("tool result is too large".to_owned()))?,
                estimated_tokens: 0,
                attachment_count: 0,
                purpose: route.purpose,
                retention: route.retention,
                residency: route.residency,
                policy_version: route.policy_version,
                consent_reference: route.consent_reference,
            };
            let decision = if let Some(source) = &retained_context {
                self.runtime
                    .authorize_tool_source_egress(
                        lease.principal_reference(),
                        &manifest,
                        std::slice::from_ref(source),
                    )
                    .await?
            } else {
                self.runtime
                    .authorize_egress(lease.principal_reference(), &manifest)
                    .await?
            };
            let audit_result = self.egress_audit.record(&manifest, &decision).await;
            let (final_state, model_input, decision_id, manifest_hash, final_authorization_code) =
                if audit_result.is_err() {
                    (
                        AiApplicationToolCallState::EgressAuditFailed,
                        None,
                        None,
                        None,
                        "egress_audit_failed".to_owned(),
                    )
                } else if decision.authorize(&manifest).is_err() {
                    (
                        AiApplicationToolCallState::EgressDenied,
                        None,
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        "egress_denied".to_owned(),
                    )
                } else {
                    (
                        state,
                        Some(ModelInputBlock::ToolResult {
                            call_id: provider_call.call_id().to_owned(),
                            tool_id: provider_call.tool_id().as_str().to_owned(),
                            output: model_output.clone(),
                        }),
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        authorization_code,
                    )
                };
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::ProtectResult)?;
            let protected_result = if let Some(retained) = &retained {
                retained.protected_result.clone()
            } else {
                self.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_tool_calls",
                        id.0,
                        "protected_result",
                        &context.scope,
                    ),
                    model_output,
                )
                .await?
            };
            let event_id = Uuid::new_v4();
            let inbox_event_id = Uuid::new_v4();
            let protected_event = self
                .protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_session_events",
                        event_id,
                        "protected_payload",
                        &context.scope,
                    ),
                    json!({
                        "toolCallId": id.0,
                        "runId": lease.run_id().0,
                        "toolId": provider_call.tool_id().as_str(),
                        "state": final_state.as_str(),
                    }),
                )
                .await?;
            let protected_inbox_event = self
                .protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_inbox_events",
                        inbox_event_id,
                        "protected_payload",
                        &context.scope,
                    ),
                    json!({
                        "toolCallId": id.0,
                        "runId": lease.run_id().0,
                        "toolId": provider_call.tool_id().as_str(),
                        "state": final_state.as_str(),
                    }),
                )
                .await?;
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::FinishResult)?;
            let renewed = self
                .run_service
                .finish_tool_call_with_source(
                    lease,
                    PreparedToolCallFinish {
                        id: id.0,
                        state: final_state.as_str().to_owned(),
                        protected_result,
                        authorization_code: final_authorization_code,
                        authorization_policy_version: policy_version,
                        authorization_state_digest,
                        disclosure_schema_fingerprint: if failure_code.is_some() {
                            safe_failure_disclosure_fingerprint()
                        } else {
                            disclosure_fingerprint
                        },
                        result_classification: classification_value(classification).to_owned(),
                        result_egress_decision_id: decision_id,
                        result_egress_manifest_hash: manifest_hash,
                        application_audit_ref,
                        event_id,
                        inbox_event_id,
                        protected_event,
                        protected_inbox_event,
                        correlation_id: context.correlation_id,
                        expected_provider_call_key: provider_call_key,
                        expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                        expected_owner_principal_kind: session.owner_principal_kind,
                        expected_owner_subject: session.owner_subject,
                        expected_scope_kind: context.scope.kind,
                        expected_scope_id: context.scope.id,
                        expected_tenant_id: context.scope.tenant_id,
                    },
                    retained.map(|source| source.protected_source),
                )
                .await?;
            Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall {
                    id,
                    provider_call_id: provider_call.call_id().to_owned(),
                    state: final_state,
                    model_input,
                    egress_manifest: decision_id.map(|_| manifest),
                    failure_code,
                    lease: renewed,
                },
            )))
        })
        .await;
        match finalization {
            Ok(outcome) => Ok(outcome),
            Err(error) if matches!(mode, UnapprovedToolMode::AutomaticMutation) => {
                match self
                    .mark_automatic_recovery(
                        lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await
                {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    async fn mark_automatic_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "automatic_mutation_uncertain",
                    Some("automatic_mutation_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}
