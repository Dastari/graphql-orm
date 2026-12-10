//! Source envelope, provider snapshot, session binding, and budget validation.

use graphql_orm::graphql::errors::OrmPublicError;

use super::super::support::validate_native_order;
use super::super::types::SOURCE_KIND;
use super::entrypoint::NativeSourceValidationContext;
use crate::AiError;
use crate::orm_checkpoints::payloads::ProviderResultSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    checkpoint_budget_matches, principal_reference_kind, valid_reference, validate_session_binding,
};
use crate::orm_support::map_orm;
use crate::persistence::{AiBudgetReservationRecord, AiSessionRecord};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_source_envelope(
        &self,
        ctx: &NativeSourceValidationContext<'_>,
    ) -> Result<ProviderResultSnapshot, AiError> {
        let lease = ctx.lease;
        let source = ctx.source;
        let provider: ProviderResultSnapshot =
            serde_json::from_value(source.provider_result.clone())
                .map_err(|_| AiError::Conflict)?;
        if source.format_version != 1
            || source.checkpoint_kind != SOURCE_KIND
            || source.provider_turns == 0
            || !valid_reference(&source.correlation_id)
            || source.rule_fingerprint.len() != 64
            || source.outcomes.is_empty()
            || source.outcomes.len() > 256
            || source.outcomes.len() != provider.tool_calls.len()
            || source.pending_call_index >= source.outcomes.len()
            || source.total_tool_calls
                < u32::try_from(source.outcomes.len()).map_err(|_| AiError::Conflict)?
            || source.rule_usage.provider_calls() != u64::from(source.provider_turns)
            || source.rule_usage.steps()
                != u64::from(source.provider_turns) + u64::from(source.total_tool_calls)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.lease_generation <= 0
            || provider.lease_generation > lease.lease_generation()
            || (ctx.candidate_state == "prepared"
                && (provider.attempt_id != lease.attempt_id()
                    || provider.lease_generation != lease.lease_generation()))
            || !(1..=2).contains(&provider.format_version)
            || provider
                .provider_response_id
                .as_deref()
                .is_none_or(|id| !valid_reference(id))
        {
            return Err(AiError::Conflict);
        }
        validate_native_order(
            source.pending_call_index,
            source.candidate_id,
            &provider.tool_calls,
            source.outcomes.iter().map(|outcome| {
                (
                    outcome.call_index,
                    outcome.tool_call_id,
                    outcome.provider_call_id.as_str(),
                    outcome.kind,
                    outcome.control_kind,
                )
            }),
        )?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &source.scope)?;
        let budget = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &provider.budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if !checkpoint_budget_matches(
            &budget,
            lease,
            provider.attempt_id,
            provider.lease_generation,
            &source.scope,
            &principal_reference_kind(lease.principal_reference()),
            provider.provider_kind.as_str(),
            &provider.provider_model,
        ) || budget.reasoning_effort != provider.reasoning_effort.as_str()
        {
            return Err(AiError::Conflict);
        }
        Ok(provider)
    }
}
