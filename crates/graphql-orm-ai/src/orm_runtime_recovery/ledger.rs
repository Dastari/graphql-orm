use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{MutationContext, OrderDirection, TransactionError};
use uuid::Uuid;

use super::fencing::is_epoch_not_live;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiEgressConsentRecord, AiRunRecord, AiRuntimeRecoveryRecord,
    AiRuntimeRecoveryRecordOrderByInput, CreateAiRuntimeRecoveryRecordInput,
};
use crate::{AI_SCHEMA_MODULE_VERSION, AiError, AiOrmBackend};

pub(super) const BOUND_REACHED: &str =
    "runtime recovery bound reached; nothing was changed; raise it with with_limits";

pub(super) const EPOCH_STATE_LIVE: &str = "live";
pub(super) const EPOCH_STATE_RESTORE_CLOSED: &str = "restore_closed";
pub(super) const MAXIMUM_OPERATOR_SUBJECT_BYTES: usize = 256;
pub(super) const MAXIMUM_ACKNOWLEDGEMENT_REASON_BYTES: usize = 1_024;
pub(super) const MAXIMUM_TRANSACTION_ATTEMPTS: usize = 8;

/// Whether a ledger position can belong to a recorded epoch. Recorded epochs
/// start at 1, and `i64::MAX` could never be followed by a successor, so a
/// row outside that range (the column default 0, or a crafted value) is never
/// live or acknowledgeable.
const fn valid_epoch_sequence(sequence: i64) -> bool {
    sequence >= 1 && sequence < i64::MAX
}

pub(super) fn epoch_is_live(epoch: &AiRuntimeRecoveryRecord) -> bool {
    valid_epoch_sequence(epoch.epoch_sequence)
        && epoch.state == EPOCH_STATE_LIVE
        && epoch.start_gate_open
        && epoch.recorded_locally_at.is_some()
}

pub(super) fn epoch_is_local_restore_closure(epoch: &AiRuntimeRecoveryRecord) -> bool {
    valid_epoch_sequence(epoch.epoch_sequence)
        && epoch.state == EPOCH_STATE_RESTORE_CLOSED
        && !epoch.start_gate_open
        && epoch.recorded_locally_at.is_some()
}

pub(super) fn valid_text(value: &str, maximum: usize) -> bool {
    !value.trim().is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
}

/// Whether the store already holds runs, approvals or egress consents.
pub(super) async fn holds_prior_ai_state(
    tx: &mut MutationContext<'_, AiOrmBackend>,
) -> Result<bool, OrmPublicError> {
    let runs = tx
        .query::<AiRunRecord>()
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let approvals = tx
        .query::<AiApprovalRecord>()
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let consents = tx
        .query::<AiEgressConsentRecord>()
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(!runs.is_empty() || !approvals.is_empty() || !consents.is_empty())
}

pub(super) async fn current_epoch(
    tx: &mut MutationContext<'_, AiOrmBackend>,
) -> Result<Option<AiRuntimeRecoveryRecord>, OrmPublicError> {
    tx.query::<AiRuntimeRecoveryRecord>()
        .order_by(AiRuntimeRecoveryRecordOrderByInput {
            epoch_sequence: Some(OrderDirection::Desc),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)
}

/// The ledger position after `current`. Refuses when either position is
/// outside the recordable range, so no epoch is ever recorded at a position
/// that every fence would refuse.
pub(super) fn next_sequence(current: i64) -> Result<i64, OrmPublicError> {
    current
        .checked_add(1)
        .filter(|next| valid_epoch_sequence(current) && valid_epoch_sequence(*next))
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))
}

pub(super) struct PreparedEpoch {
    pub(super) id: Uuid,
    pub(super) sequence: i64,
    pub(super) module_fingerprint: String,
    pub(super) state: &'static str,
    pub(super) fatal_issue_count: u64,
    pub(super) warning_count: u64,
    pub(super) action_counts: serde_json::Value,
    pub(super) operator_subject: Option<String>,
    pub(super) now: i64,
}

pub(super) async fn insert_epoch(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    epoch: PreparedEpoch,
) -> Result<(), OrmPublicError> {
    let to_i64 = |value: u64| {
        i64::try_from(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
    };
    tx.insert::<AiRuntimeRecoveryRecord>(CreateAiRuntimeRecoveryRecordInput {
        id: epoch.id,
        epoch_sequence: epoch.sequence,
        module_version: AI_SCHEMA_MODULE_VERSION.to_owned(),
        module_fingerprint: epoch.module_fingerprint,
        state: epoch.state.to_owned(),
        start_gate_open: epoch.state == EPOCH_STATE_LIVE,
        recorded_locally_at: Some(epoch.now),
        fatal_issue_count: to_i64(epoch.fatal_issue_count)?,
        warning_count: to_i64(epoch.warning_count)?,
        action_counts: epoch.action_counts,
        operator_subject: epoch.operator_subject,
        completed_at: Some(epoch.now),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

pub(super) fn bounded_limit(maximum: usize) -> i64 {
    i64::try_from(maximum.saturating_add(1)).unwrap_or(i64::MAX)
}

pub(super) fn bound_reached() -> OrmPublicError {
    OrmPublicError::with_message(OrmErrorCode::Conflict, BOUND_REACHED)
}

pub(super) fn retryable(error: &TransactionError) -> bool {
    let public = error.public_error();
    public.message != BOUND_REACHED
        && (matches!(error, TransactionError::Retryable(_))
            || matches!(
                public.code,
                OrmErrorCode::Conflict | OrmErrorCode::ConstraintViolation
            ))
}

pub(super) fn map_transaction(error: TransactionError) -> AiError {
    let public = error.public_error();
    if !is_epoch_not_live(public) && public.message == BOUND_REACHED {
        return AiError::InvalidConfiguration(BOUND_REACHED.to_owned());
    }
    crate::orm_support::map_transaction(error)
}
