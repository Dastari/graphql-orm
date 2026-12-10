use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use super::service::OrmAiLiveDeltaService;
use super::validation::{valid_reference, validate_session_binding};
use crate::orm_runs::PreparedLiveDeltaEvent;
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiError, AiLiveDeltaBatch, AiLiveDeltaKind, AiLiveDeltaPersistenceContext, AiLiveDeltaSink,
    AiRunLease, ContentProtectionContext,
};

#[async_trait]
impl AiLiveDeltaSink for OrmAiLiveDeltaService {
    async fn persist_batch(
        &self,
        lease: &AiRunLease,
        context: &AiLiveDeltaPersistenceContext,
        batch: &AiLiveDeltaBatch,
    ) -> Result<(), AiError> {
        if lease.session_id() != context.session_id()
            || lease.run_id() != context.run_id()
            || lease.attempt_id() != context.attempt_id()
            || lease.lease_generation() != context.lease_generation()
            || context.scope().kind.trim().is_empty()
            || context.scope().id.trim().is_empty()
            || !valid_reference(context.correlation_id())
            || context.provider_model().trim().is_empty()
            || context.provider_model().len() > 1_024
            || context
                .provider_response_id()
                .is_some_and(|value| !valid_reference(value))
            || batch.text().is_empty()
            || batch.text().len() > self.limits.maximum_batch_bytes()
        {
            return Err(AiError::Conflict);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, context.scope())?;
        let (principal, policy) = self.current_policy(lease, context.scope()).await?;
        let event_id = Uuid::new_v4();
        let kind = match batch.kind() {
            AiLiveDeltaKind::Text => "text",
            AiLiveDeltaKind::ReasoningSummary => "reasoning_summary",
        };
        let payload = json!({
            "formatVersion": 1,
            "provisional": true,
            "runId": lease.run_id().0,
            "attemptId": lease.attempt_id(),
            "leaseGeneration": lease.lease_generation(),
            "providerKind": context.provider_kind().as_str(),
            "providerModel": context.provider_model(),
            "providerResponseId": context.provider_response_id(),
            "budgetReservationId": context.budget_reservation_id().0,
            "batchSequence": batch.sequence(),
            "kind": kind,
            "text": batch.text(),
            "byteCount": batch.text().len(),
        });
        let protected_payload = self
            .protect(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_session_events".to_owned(),
                    row_id: event_id.to_string(),
                    field: "protected_payload".to_owned(),
                    scope: context.scope().clone(),
                },
                payload,
            )
            .await?;
        let (current, current_policy) = self.current_policy(lease, context.scope()).await?;
        if current_policy != policy
            || current.reference() != lease.principal_reference()
            || principal.reference() != lease.principal_reference()
        {
            return Err(AiError::ReauthorizationFailed);
        }
        self.run_service
            .append_live_delta_event(
                lease,
                PreparedLiveDeltaEvent {
                    id: event_id,
                    event_type: "provider_live_delta".to_owned(),
                    protected_payload,
                    correlation_id: context.correlation_id().to_owned(),
                    provider_kind: context.provider_kind().as_str().to_owned(),
                    provider_model: context.provider_model().to_owned(),
                    budget_reservation_id: context.budget_reservation_id().0,
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: session.scope_kind,
                    expected_scope_id: session.scope_id,
                    expected_tenant_id: session.tenant_id,
                },
            )
            .await
    }
}
