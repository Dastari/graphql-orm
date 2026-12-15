//! Opening and re-authorizing one claimed wait.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use crate::orm_runs::recovery_filtering_excluded;
use crate::orm_subscription_waits::protected::{
    ProtectedProviderResult, ProtectedResolvedCall, ProtectedWaitRequest,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{enforce_size, valid_provider_snapshot};
use crate::orm_subscription_waits::types::AiSubscriptionWaitClaim;
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::orm_tools::{canonical_json_hash, row_records_parts};
use crate::persistence::{
    AiRunCheckpointRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaiterRecord,
    AiToolCallRecord,
};
use crate::{
    AiDisclosureSchema, AiEgressManifest, AiError, AiGraphqlSubscriptionCondition, AiRuleRunUsage,
    AiRunState, AiSubscriptionReplayPosition, AiToolCallId, AiToolDescriptor,
    AiToolResultEgressRoute, GraphqlInvocationContext, ModelContinuation, ToolGraphqlRequest,
};

pub(in crate::orm_subscription_waits) struct OpenedWait {
    pub(in crate::orm_subscription_waits) waiter: AiSubscriptionWaiterRecord,
    pub(in crate::orm_subscription_waits) principal_reference: PrincipalReference,
    pub(in crate::orm_subscription_waits) descriptor: AiToolDescriptor,
    pub(in crate::orm_subscription_waits) disclosure_schema: AiDisclosureSchema,
    pub(in crate::orm_subscription_waits) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(in crate::orm_subscription_waits) request: ToolGraphqlRequest,
    pub(in crate::orm_subscription_waits) route: AiToolResultEgressRoute,
    pub(in crate::orm_subscription_waits) continuation: ModelContinuation,
    pub(in crate::orm_subscription_waits) replay_transfers: Vec<AiEgressManifest>,
    pub(in crate::orm_subscription_waits) provider_kind: String,
    pub(in crate::orm_subscription_waits) provider_model: String,
    pub(in crate::orm_subscription_waits) budget_reservation_id: Uuid,
    pub(in crate::orm_subscription_waits) provider_call_id: String,
    pub(in crate::orm_subscription_waits) tool_id: String,
    pub(in crate::orm_subscription_waits) rule_fingerprint: String,
    pub(in crate::orm_subscription_waits) rule_usage: AiRuleRunUsage,
    pub(in crate::orm_subscription_waits) provider_turns: u32,
    pub(in crate::orm_subscription_waits) total_tool_calls: u32,
    pub(in crate::orm_subscription_waits) position: AiSubscriptionReplayPosition,
    pub(in crate::orm_subscription_waits) resolved_call: Option<ProtectedResolvedCall>,
}

/// Why a claimed wait could not be opened.
pub(super) enum OpenClaimError {
    /// What the wait stored is malformed, fails its protection check or
    /// contradicts itself. No later claim can read it differently.
    StoredStateInvalid,
    /// Any other refusal or failure.
    Other(AiError),
}

impl From<AiError> for OpenClaimError {
    fn from(error: AiError) -> Self {
        Self::Other(error)
    }
}

/// [`AiError::Conflict`] from reading one stored value says that the value is
/// damaged.
fn stored_value_error(error: AiError) -> OpenClaimError {
    match error {
        AiError::Conflict => OpenClaimError::StoredStateInvalid,
        error => OpenClaimError::Other(error),
    }
}

impl OrmAiSubscriptionWaitService {
    /// The error for a linked row of a claimed wait that was not found.
    ///
    /// Only a row that is certainly gone is a refusal, which closes the wait.
    /// A row that a policy may be hiding is an operational failure: the claim
    /// lapses and the wait stays open.
    async fn missing_wait_row(&self) -> AiError {
        if recovery_filtering_excluded(self.database()).await {
            AiError::NotFound
        } else {
            AiError::PersistenceFailed
        }
    }

    pub(super) async fn open_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
    ) -> Result<OpenedWait, OpenClaimError> {
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &claim.waiter_id.0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let now = self.clock.now().unix_timestamp();
        if waiter.run_id != claim.run_id.0
            || waiter.state != "claimed"
            || waiter.claim_owner.as_deref() != Some(claim.worker_id.as_str())
            || waiter.claim_generation != claim.claim_generation
            || waiter.claim_expires_at != Some(claim.claim_expires_at.unix_timestamp())
            || waiter.claim_expires_at.is_none_or(|expires| expires <= now)
            || waiter.row_version != claim.row_version
        {
            return Err(AiError::Conflict.into());
        }
        let Some(session) =
            AiSessionRecord::find_by_id(self.custody_database(), &waiter.session_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(self.missing_wait_row().await.into());
        };
        let Some(run) = AiRunRecord::find_by_id(self.custody_database(), &waiter.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(self.missing_wait_row().await.into());
        };
        let Some(call) =
            AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(self.missing_wait_row().await.into());
        };
        let Some(source_checkpoint) = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.source_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(self.missing_wait_row().await.into());
        };
        let Some(parked_checkpoint) = AiRunCheckpointRecord::find_by_id(
            self.custody_database(),
            &waiter.parked_checkpoint_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Err(self.missing_wait_row().await.into());
        };
        if run.session_id != waiter.session_id
            || run.state != AiRunState::WaitingSubscription.as_str()
            || run.attempt_id.is_some()
            || run.lease_owner.is_some()
            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
            || call.run_id != run.id
            || call.state != "waiting_subscription"
            || call.id != waiter.tool_call_id
            || call.completed_at.is_some()
            || source_checkpoint.id != waiter.source_checkpoint_id
            || source_checkpoint.run_id != waiter.run_id
            || source_checkpoint.attempt_id != waiter.source_attempt_id
            || source_checkpoint.lease_generation != waiter.source_lease_generation
            || source_checkpoint.checkpoint_kind != "provider_turn_persisted"
            || source_checkpoint.checkpoint_hash != waiter.source_checkpoint_fingerprint
            || parked_checkpoint.id != waiter.parked_checkpoint_id
            || parked_checkpoint.run_id != waiter.run_id
            || parked_checkpoint.attempt_id != waiter.source_attempt_id
            || parked_checkpoint.lease_generation != waiter.source_lease_generation
            || parked_checkpoint.checkpoint_kind != "subscription_wait_parked"
            || parked_checkpoint.checkpoint_hash != waiter.parked_checkpoint_fingerprint
            || parked_checkpoint.protected_state.is_none()
        {
            return Err(OpenClaimError::StoredStateInvalid);
        }
        if session.state == "deleting" && session.deleted_at.is_some() {
            if session.owner_principal_kind != waiter.owner_principal_kind
                || session.owner_subject != waiter.owner_subject
            {
                return Err(AiError::PersistenceFailed.into());
            }
            if let Ok(reference) =
                serde_json::from_value::<PrincipalReference>(waiter.principal_reference.clone())
                && (crate::orm_support::reference_principal_kind(&reference)
                    != session.owner_principal_kind
                    || reference.subject != session.owner_subject
                    || reference
                        .tenant_id
                        .as_ref()
                        .is_some_and(|tenant_id| session.tenant_id.as_ref() != Some(tenant_id)))
            {
                return Err(AiError::PersistenceFailed.into());
            }
            return Err(AiError::NotFound.into());
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| OpenClaimError::StoredStateInvalid)?;
        if canonical_json_hash(&waiter.principal_reference)?
            != waiter.principal_reference_fingerprint
            || principal_reference.subject != waiter.owner_subject
        {
            return Err(OpenClaimError::StoredStateInvalid);
        }
        let principal = self
            .runtime
            .resolve_durable_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_waiter_session(&principal, &session, &waiter, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let protected_request = waiter
            .protected_request
            .as_ref()
            .ok_or(OpenClaimError::StoredStateInvalid)?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                protected_request,
            )
            .await
            .map_err(stored_value_error)?;
        enforce_size(&request_value, self.limits.maximum_protected_request_bytes)?;
        let payload: ProtectedWaitRequest = serde_json::from_value(request_value.clone())
            .map_err(|_| OpenClaimError::StoredStateInvalid)?;
        let cursor_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_cursor",
                    &scope,
                ),
                waiter
                    .protected_cursor
                    .as_ref()
                    .ok_or(OpenClaimError::StoredStateInvalid)?,
            )
            .await
            .map_err(stored_value_error)?;
        let position: AiSubscriptionReplayPosition =
            serde_json::from_value(cursor_value).map_err(|_| OpenClaimError::StoredStateInvalid)?;
        if !position.has_valid_fingerprint() || position.fingerprint() != waiter.cursor_fingerprint
        {
            return Err(OpenClaimError::StoredStateInvalid);
        }
        let provider: ProtectedProviderResult =
            serde_json::from_value(payload.provider_result.clone())
                .map_err(|_| OpenClaimError::StoredStateInvalid)?;
        let provider_tool = provider
            .tool_calls
            .first()
            .ok_or(OpenClaimError::StoredStateInvalid)?;
        // The provider-facing call this wait answers, and the subscription
        // it observes: the same for a direct wait, the stored resolution for
        // a broker-routed one.
        let (subscription_id, subscription_plan) =
            Self::stored_subscription_call(&payload, provider_tool)?;
        if payload.scope != scope
            || payload.source_id != waiter.source_id
            || payload.source_registration_fingerprint != waiter.source_registration_fingerprint
            || payload.capability_fingerprint != waiter.capability_fingerprint
            || payload.plan_fingerprint != waiter.plan_fingerprint
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || !(1..=2).contains(&provider.format_version)
            || provider.session_id != waiter.session_id
            || provider.run_id != waiter.run_id
            || provider.attempt_id != waiter.source_attempt_id
            || provider.lease_generation != waiter.source_lease_generation
            || provider.tool_calls.len() != 1
            || !valid_provider_snapshot(&provider, &payload.pending_continuation)
            || provider.budget_reservation_id
                != call
                    .budget_reservation_id
                    .ok_or(OpenClaimError::StoredStateInvalid)?
            || provider.provider_response_id != call.provider_response_id
            || provider.provider_kind.as_str()
                != call
                    .provider_kind
                    .as_deref()
                    .ok_or(OpenClaimError::StoredStateInvalid)?
            || provider.provider_model
                != call
                    .provider_model
                    .as_deref()
                    .ok_or(OpenClaimError::StoredStateInvalid)?
            || !row_records_parts(
                &call,
                &provider_tool.call_id,
                &provider_tool.tool_id,
                &provider_tool.tool_fingerprint,
                &provider_tool.arguments,
            )?
            || (payload.resolved_call.is_some() != call.provider_tool_id.is_some())
            || call.tool_id != subscription_id.as_str()
            || call.tool_fingerprint != payload.capability_fingerprint
            || canonical_json_hash(&subscription_plan)? != call.argument_hash
            || canonical_json_hash(&payload.variables)? != waiter.variables_fingerprint
            || canonical_json_hash(
                &serde_json::to_value(&payload.condition)
                    .map_err(|_| AiError::PersistenceFailed)?,
            )? != waiter.condition_fingerprint
        {
            return Err(OpenClaimError::StoredStateInvalid);
        }
        // A removed or replaced subscription is stale before anything else
        // is compared against it; a broker-routed one must also still be
        // admitted by the broker it was registered through.
        self.current_subscription_capability(&subscription_id, &payload.capability_fingerprint)?;
        self.readmit_stored_broker_call(
            payload.resolved_call.as_ref(),
            &principal_reference,
            &waiter,
        )
        .await?;
        if payload.resolved_call.is_none() {
            let provider_definition = self
                .runtime
                .tool_catalog()
                .subscription_capability_model_definition(
                    &subscription_id,
                    provider_tool.provider_name.clone(),
                )?;
            if provider_definition.provider_name != provider_tool.provider_name
                || provider_definition.fingerprint != provider_tool.tool_fingerprint
            {
                return Err(AiError::Conflict.into());
            }
        }
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &subscription_id,
                &payload.capability_fingerprint,
                subscription_plan,
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _timeout_seconds,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if descriptor != payload.descriptor
            || disclosure_schema != payload.disclosure_schema
            || variables != payload.variables
            || condition != payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict.into());
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let semantic = contract.semantic_operation().ok_or(AiError::Conflict)?;
        if contract.target_id.as_str() != waiter.target_id
            || contract.schema_fingerprint != waiter.target_schema_fingerprint
            || contract.operation_name != waiter.operation_name
            || contract.document_hash != waiter.operation_document_hash
            || contract.result_projection_fingerprint != waiter.result_projection_fingerprint
            || contract.disclosure_schema_fingerprint != waiter.disclosure_schema_fingerprint
            || semantic.catalog_fingerprint() != waiter.semantic_catalog_fingerprint
            || semantic.operation_fingerprint() != waiter.operation_fingerprint
        {
            return Err(AiError::Conflict.into());
        }
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: crate::AiRunId(waiter.run_id),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: payload.correlation_id.clone(),
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &payload.rule_fingerprint,
            payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let source = self.sources.resolve_compiled(&descriptor)?;
        if source.descriptor.source_id() != waiter.source_id
            || source.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict.into());
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        Ok(OpenedWait {
            waiter,
            principal_reference,
            descriptor,
            disclosure_schema,
            condition,
            request,
            route,
            continuation: payload.pending_continuation,
            replay_transfers: payload.replay_tool_transfers,
            provider_kind: provider.provider_kind.as_str().to_owned(),
            provider_model: provider.provider_model,
            budget_reservation_id: provider.budget_reservation_id,
            provider_call_id: provider_tool.call_id.clone(),
            tool_id: provider_tool.tool_id.clone(),
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            position,
            resolved_call: payload.resolved_call,
        })
    }
}
