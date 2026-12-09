//! Quarantine transition for malformed persisted provider-session bindings.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use crate::{AiOrmBackend, AiProviderSessionState};

/// Moves a binding whose durable state fails validation to the terminal
/// `cleanup_exhausted` state with an audited safe reason, so operators see
/// it with other bindings that need manual provider cleanup and the
/// cleanup scan never examines it again.
pub(super) async fn quarantine_malformed_binding(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    candidate: &AiProviderSessionBindingRecord,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_state_invalid";
    let outcome = tx
        .compare_and_swap::<AiProviderSessionBindingRecord>(
            &candidate.id,
            candidate.row_version,
            AiProviderSessionBindingRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(candidate.state.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                state: Some(AiProviderSessionState::CleanupExhausted.as_str().to_owned()),
                last_run_id: Some(candidate.claimed_run_id.or(candidate.last_run_id)),
                claimed_run_id: Some(None),
                claimed_attempt_id: Some(None),
                claimed_run_lease_generation: Some(None),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                cleanup_owner: Some(None),
                cleanup_lease_expires_at: Some(None),
                cleanup_next_attempt_at: Some(None),
                cleanup_retry_count: Some(candidate.cleanup_retry_count.max(1)),
                cleanup_reason_code: Some(Some(REASON.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    append_audit(
        tx,
        "ai.provider_session.cleanup_quarantined",
        candidate.id,
        REASON,
        candidate
            .claimed_run_id
            .or(candidate.last_run_id)
            .unwrap_or(candidate.session_id),
        now,
    )
    .await
}
