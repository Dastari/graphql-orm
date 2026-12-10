use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::super::service::OrmAiSubscriptionWaitService;
use super::super::support::{ProtectedWaitOutcome, ProtectedWaitRequest};
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::orm_tools::canonical_json_hash;
use crate::persistence::{
    AiRunCheckpointRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaiterRecord,
};
use crate::{AiError, AiRunLease, AiScope};

pub(super) struct OpenedWaitAdoption {
    pub(super) adoption: AiSubscriptionWaitAdoptionRecord,
    pub(super) waiter: AiSubscriptionWaiterRecord,
    pub(super) principal_reference: PrincipalReference,
    pub(super) scope: AiScope,
    pub(super) request_payload: ProtectedWaitRequest,
    pub(super) outcome: ProtectedWaitOutcome,
}

pub(super) struct ValidatedWaitAdoption {
    pub(super) adoption: AiSubscriptionWaitAdoptionRecord,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) continuation: crate::AiAgentContinuation,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: crate::AiRuleRunUsage,
}

impl OrmAiSubscriptionWaitService {
    pub(in crate::orm_subscription_waits) async fn adopt_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let checkpoint = AiRunCheckpointRecord::find_by_id(self.custody_database(), &checkpoint_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind != "subscription_wait_adopted" {
            return Ok(None);
        }
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if lease.latest_checkpoint_id() != Some(checkpoint_id)
            || waiter.state != "adopted"
            || waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.waiter_id != waiter.id
            || adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || adoption.state != "queued"
            || adoption.claimed_attempt_id.is_some()
            || adoption.claimed_lease_generation.is_some()
            || adoption.consumed_at.is_some()
            || adoption.checkpoint_fingerprint != checkpoint.checkpoint_hash
            || checkpoint.run_id != waiter.run_id
            || checkpoint.attempt_id != waiter.source_attempt_id
            || checkpoint.lease_generation != waiter.source_lease_generation
            || checkpoint.protected_state.is_none()
            || adoption.protected_outcome.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if &principal_reference != lease.principal_reference()
            || canonical_json_hash(&waiter.principal_reference)?
                != waiter.principal_reference_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_current_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_session(&principal, &session, lease, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let request_payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let outcome_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    adoption.id,
                    "protected_outcome",
                    &scope,
                ),
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        if canonical_json_hash(&outcome_value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let outcome: ProtectedWaitOutcome =
            serde_json::from_value(outcome_value).map_err(|_| AiError::PersistenceFailed)?;
        let validated = self
            .validate_adoption(
                lease,
                OpenedWaitAdoption {
                    adoption,
                    waiter,
                    principal_reference,
                    scope,
                    request_payload,
                    outcome,
                },
            )
            .await?;
        self.claim_adoption(lease, &validated.adoption).await?;
        Ok(Some(crate::AiAdoptedReadOnlyToolBatch::new(
            validated.adoption.id,
            validated.provider_turns,
            validated.total_tool_calls,
            validated.scope,
            validated.continuation,
            validated.rule_fingerprint,
            validated.rule_usage,
        )))
    }
}
