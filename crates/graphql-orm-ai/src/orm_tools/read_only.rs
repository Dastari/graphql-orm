//! Read-only application-tool execution and unexecuted-failure persistence.
use super::*;

impl OrmAiApplicationToolCallService {
    /// Executes one exact provider-requested, explicitly enabled read query.
    ///
    /// The provider call must originate from a successful exactly bound turn.
    /// Arguments are protected and persisted before execution. The service
    /// rehydrates and checks access, invokes [`AiRuntime::execute_tool`] (which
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
            None,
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

    /// Persists one deterministic read rejection through the same fenced row,
    /// protected event, egress, and continuation path used by successful tool
    /// calls. This is also used when current policy rejects before resolver
    /// dispatch; no synthetic in-memory failure is authoritative.
    ///
    /// # Errors
    ///
    /// Returns an error for stale fences/bindings, unavailable protection,
    /// denied egress auditing, or irreconcilable persistence state.
    pub async fn persist_safe_read_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_unexecuted_failure(
            lease,
            provider_result,
            context,
            route,
            code,
            "read_only",
            false,
        )
        .await
    }

    // Called only by the read rejection path or the crate-owned native
    // classification boundary, before that boundary dispatches any executor.
    // This receipt does not attest absence of earlier domain/idempotency work.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn persist_unexecuted_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mut code: crate::AiApplicationToolFailureCode,
        risk: &str,
        native_preflight: bool,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let encoded_arguments = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if encoded_arguments.len() > self.limits.maximum_argument_bytes {
            if native_preflight {
                return Err(AiError::InvalidInput(
                    "tool arguments exceed the configured limit".to_owned(),
                ));
            }
            code = crate::AiApplicationToolFailureCode::InvalidArguments;
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let scope_allowed = self
            .runtime
            .access_policy()
            .can_access_scope(
                principal.principal(),
                &context.scope,
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        let session_allowed = self
            .runtime
            .access_policy()
            .can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        if !scope_allowed || !session_allowed {
            if native_preflight {
                return Err(AiError::Forbidden);
            }
            code = crate::AiApplicationToolFailureCode::AuthorizationDenied;
        }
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
                    awaits_approval: false,
                    execution_provenance: None,
                    native_preflight_refusal: native_preflight.then(|| {
                        std::sync::Arc::new(native_preflight::receipt(
                            code,
                            provider_call.tool_fingerprint(),
                            &argument_hash,
                        ))
                    }),
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments,
                    argument_hash,
                    risk: risk.to_owned(),
                    idempotency_key: Some(format!("ai-tool:{provider_call_key}")),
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
        let output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
        let output_bytes = serde_json::to_vec(&output).map_err(|_| AiError::PersistenceFailed)?;
        // Closed failure envelopes fit every valid broker session limit, so
        // pre-dispatch only needs the application cap. The reserved tool ID
        // identifies metadata even when the offered definition was rejected.
        let metadata = crate::AiCapabilityBrokerOperation::from_tool_id(provider_call.tool_id())
            .is_some_and(|operation| !operation.reaches_resolver());
        let send_output = !metadata || output_bytes.len() <= self.limits.maximum_model_output_bytes;
        let outbound_bytes = if send_output {
            output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool failure is too large".to_owned()))?
        } else {
            0
        };
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: context.scope.clone(),
            session_id: Some(active_lease.session_id()),
            run_id: Some(active_lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: id.0.to_string(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::TrustedRuntime,
            }],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool failure is too large".to_owned()))?,
            estimated_tokens: if send_output {
                output_bytes.len() as u64
            } else {
                0
            },
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = self
            .runtime
            .authorize_egress(active_lease.principal_reference(), &manifest)
            .await?;
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (state, model_input, decision_id, manifest_hash) = if audit_result.is_err() {
            // Retain the renewed fence and a terminal row even when the
            // safe rejection cannot be audited for provider disclosure.
            // Returning here would strand the row in `executing` and
            // leave the caller holding the pre-start lease.
            (
                AiApplicationToolCallState::EgressAuditFailed,
                None,
                None,
                None,
            )
        } else if decision.authorize(&manifest).is_ok() {
            // A suppressed result has an audit event, but no tool-result
            // proof that a provider continuation can replay.
            (
                AiApplicationToolCallState::ExecutionFailed,
                send_output.then(|| ModelInputBlock::ToolResult {
                    call_id: provider_call.call_id().to_owned(),
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    output: output.clone(),
                }),
                send_output.then_some(decision.id.0),
                send_output.then(|| decision.manifest_hash.clone()),
            )
        } else {
            (
                AiApplicationToolCallState::EgressDenied,
                None,
                Some(decision.id.0),
                Some(decision.manifest_hash.clone()),
            )
        };
        let protected_result = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": active_lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": state.as_str(),
            "code": code.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload.clone(),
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
                terminal_payload,
            )
            .await?;
        let renewed = self
            .run_service
            .finish_tool_call(
                &active_lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: state.as_str().to_owned(),
                    protected_result,
                    authorization_code: if state == AiApplicationToolCallState::EgressAuditFailed {
                        "egress_audit_failed".to_owned()
                    } else {
                        code.as_str().to_owned()
                    },
                    authorization_policy_version: None,
                    authorization_state_digest: None,
                    disclosure_schema_fingerprint: safe_failure_disclosure_fingerprint(),
                    result_classification: "public".to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref: None,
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
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code: Some(code),
            lease: renewed,
        })
    }
}
