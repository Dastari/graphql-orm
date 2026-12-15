//! Consequential approval request preparation and staging.
use super::*;

impl OrmAiConsequentialToolCallService {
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
            .prepare_consequential_request(lease, provider_result, context, id, None)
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

    /// [`Self::request_approval`] for a generated mutation a broker execute
    /// call resolved to. Test-only: the classified native coordinator routes
    /// brokered approvals through [`Self::prepare_brokered_native_approval`],
    /// which shares the same preparation.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) async fn request_brokered_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        resolved: ResolvedApplicationCall,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let id = AiToolCallId::new();
        let prepared = self
            .prepare_consequential_request(lease, provider_result, context, id, Some(resolved))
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
            false,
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
        brokered: Option<ResolvedApplicationCall>,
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
        let resolved = match brokered {
            Some(resolved) => resolved.bind_provider_call(provider_call)?,
            None => ResolvedApplicationCall::direct(provider_call),
        };
        let argument_bytes = serde_json::to_vec(&resolved.arguments)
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
        let argument_hash = canonical_json_hash(&resolved.arguments)?;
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
                .descriptor(&resolved.tool_id)
                .cloned()
        {
            // A reviewed static mutation is only ever offered directly.
            if resolved.is_brokered() {
                return Err(AiError::Forbidden);
            }
            validate_approval_descriptor(&descriptor, &resolved.tool_fingerprint)?;
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                resolved.arguments.clone(),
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
                &resolved.tool_id,
                &resolved.tool_fingerprint,
                resolved.arguments.clone(),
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
                resolved.tool_fingerprint.clone(),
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
            resolved.approval_broker_origin(),
        )?;
        let protected_payload = resolved.protected_arguments()?;
        let protected_arguments = crate::orm_support::heap_future(|| {
            self.application_tools.protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                protected_payload,
            )
        })
        .await?;
        self.application_tools
            .runtime
            .require_selected_adapter(session.execution_selection.as_deref(), provider_result)?;
        let provenance = if !resolved.is_brokered()
            && self
                .application_tools
                .runtime
                .tool_catalog()
                .descriptor(&resolved.tool_id)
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
        self.application_tools.runtime.preflight_tool_result_media(
            &descriptor,
            self.application_tools.runtime.provider_adapter(
                provider_result.provider_kind(),
                &provider_result
                    .model_inference_manifest()
                    .provider_profile_id,
            ),
        )?;
        let call = PreparedToolCallStart {
            awaits_approval: true,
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
            provider_tool_id: resolved.provider_columns().0,
            provider_tool_fingerprint: resolved.provider_columns().1,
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
}
