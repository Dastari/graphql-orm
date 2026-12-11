//! Native approval preparation and finalisation for supervised consequential calls.
use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeApprovalPreparation {
    pub(crate) context: AiApplicationToolCallContext,
    pub(crate) binding: AiApprovalBinding,
    pub(crate) preview: AiCanonicalActionPreview,
    pub(crate) tool_maturity: ToolMaturity,
}

impl OrmAiConsequentialToolCallService {
    /// Protects an exact native callback action without granting approval or
    /// releasing the running provider's lease. Requires an authenticated
    /// retained-provider claim and configured session lifecycle service.
    ///
    /// # Errors
    ///
    /// Fails closed for ephemeral providers, stale authority, changed tool
    /// contracts, unavailable protection, or a conflicting durable candidate.
    pub async fn prepare_native_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        self.prepare_native_approval_inner(lease, provider_result, context, None)
            .await
    }

    /// Prepares the native approval of one approval-required generated
    /// mutation a fixed-broker execute call resolved to, exactly as
    /// [`Self::prepare_native_approval`] prepares the direct definition.
    pub(crate) async fn prepare_brokered_native_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        resolved: ResolvedApplicationCall,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        self.prepare_native_approval_inner(lease, provider_result, context, Some(resolved))
            .await
    }

    async fn prepare_native_approval_inner(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        brokered: Option<ResolvedApplicationCall>,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        if self.provider_session_service.is_none()
            || provider_result.provider_session_claim().is_none()
        {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let prepared = heap_future(|| {
            self.prepare_consequential_request(lease, provider_result, context, id, brokered)
        })
        .await?;
        let preparation = NativeApprovalPreparation {
            context: prepared.context.clone(),
            binding: prepared.binding,
            preview: prepared.preview,
            tool_maturity: prepared.tool_maturity,
        };
        let binding_hash = preparation.binding.stable_hash();
        let preview_hash = preparation.binding.preview_hash.clone();
        let preparation_value =
            serde_json::to_value(preparation).map_err(|_| AiError::PersistenceFailed)?;
        let protected_preparation = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_native_approval_candidates",
                    id.0,
                    "protected_preparation",
                    &prepared.context.scope,
                ),
                preparation_value,
            )
        })
        .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let payload =
            json!({"toolCallId": id.0, "runId": lease.run_id().0, "state": "approval_prepared"});
        let protected_event = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                payload.clone(),
            )
        })
        .await?;
        let protected_inbox_event = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                payload,
            )
        })
        .await?;
        heap_future(|| {
            self.application_tools.run_service.prepare_native_approval(
                lease,
                prepared.call,
                crate::orm_native_approvals::PreparedNativeApprovalCandidate {
                    binding_hash,
                    preview_hash,
                    protected_preparation,
                    prepared_event: PreparedToolLifecycleEvent {
                        event_id,
                        inbox_event_id,
                        protected_event,
                        protected_inbox_event,
                    },
                },
            )
        })
        .await
    }

    /// Finalizes a native candidate only after its actual provider turn settled
    /// and the durable ordered checkpoint is available. Reauthorizes the exact
    /// arguments and preview before parking the retained provider for approval.
    ///
    /// # Errors
    ///
    /// Fails closed for uncommitted provider usage, missing control receipt,
    /// changed policy/preview/source, stale lease, or unavailable retained wait.
    pub async fn finalize_prepared_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        candidate: &crate::AiPreparedNativeApproval,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        if self.provider_session_service.is_none()
            || provider_result.provider_session_claim().is_none()
            || candidate.lease().run_id() != lease.run_id()
            || candidate.lease().attempt_id() != lease.attempt_id()
            || candidate.lease().lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let retained = crate::orm_support::heap_future(|| {
            self.application_tools
                .run_service
                .load_prepared_native_approval(lease, candidate.tool_call_id())
        })
        .await?;
        let session = AiSessionRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let principal = crate::orm_support::heap_future(|| {
            self.application_tools.current_access(lease, &scope)
        })
        .await?;
        let policy = crate::orm_support::heap_future(|| {
            self.application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(principal.principal(), &scope)
        })
        .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        let clear = self
            .application_tools
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_native_approval_candidates",
                    candidate.tool_call_id().0,
                    "protected_preparation",
                    &scope,
                ),
                retained
                    .protected_preparation
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let original: NativeApprovalPreparation =
            serde_json::from_value(clear).map_err(|_| AiError::PersistenceFailed)?;
        if original.context.scope != scope
            || original.binding.stable_hash() != retained.binding_hash
            || original.binding.preview_hash != retained.preview_hash
            || provider_result
                .tool_calls()
                .get(original.context.tool_call_index)
                .is_none_or(|call| call.call_id() != candidate.provider_call_id())
        {
            return Err(AiError::Conflict);
        }
        // A broker-routed candidate is re-resolved from its stored resolved
        // identity and arguments only, never from the broker's process-local
        // loaded binding.
        let call = AiToolCallRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &candidate.tool_call_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        // The protected evidence, not the clear columns, decides whether the
        // row is broker-routed; the two must agree.
        let arguments = self
            .application_tools
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    call.id,
                    "protected_arguments",
                    &scope,
                ),
                call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let resolved = ResolvedApplicationCall::from_record(&call, arguments)?;
        let brokered = if resolved.is_brokered() {
            crate::orm_support::heap_future(|| {
                self.brokered_approval_rules_admit(lease, &scope, &resolved)
            })
            .await?;
            Some(resolved)
        } else {
            None
        };
        let current = crate::orm_support::heap_future(|| {
            self.prepare_consequential_request(
                lease,
                provider_result,
                original.context,
                candidate.tool_call_id(),
                brokered,
            )
        })
        .await?;
        if current.binding != original.binding
            || current.preview != original.preview
            || current.tool_maturity != original.tool_maturity
        {
            return Err(AiError::Conflict);
        }
        crate::orm_support::heap_future(|| {
            self.request_prepared_approval_inner(
                lease,
                provider_result,
                candidate.tool_call_id(),
                current.binding,
                current.preview,
                expires_at,
                recent_mfa_required,
                true,
            )
        })
        .await
    }
}
