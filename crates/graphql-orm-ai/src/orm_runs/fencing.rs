//! Lease fencing, persisted-state validation, checkpoint hashes, and transaction retries.

use std::sync::atomic::{AtomicU64, Ordering};

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{MutationContext, TransactionError};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use super::AiRunLease;
use crate::persistence::{AiRunRecord, AiRunRecordWhereInput};
use crate::{AiError, AiOrmBackend, AiRunId, AiRunState, AiSessionId};

const MAXIMUM_WORKER_ID_BYTES: usize = 256;
const MAXIMUM_SAFE_CODE_BYTES: usize = 200;
pub(super) const MAXIMUM_PROVIDER_REFERENCE_BYTES: usize = 1_024;

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn exact_state(state: &str) -> AiRunRecordWhereInput {
    AiRunRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Requires, inside the caller's transaction, that the store's current epoch
/// is live and that both the run row and `lease` were granted under it.
///
/// Every lease-fenced write calls this, either through
/// [`load_and_validate_active_lease`] or beside its own inline lease check.
pub(crate) async fn require_current_lease_epoch(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    lease: &AiRunLease,
) -> Result<(), OrmPublicError> {
    let epoch = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
    if run.recovery_epoch_id != Some(epoch) || lease.recovery_epoch_id != Some(epoch) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(crate) async fn load_and_validate_active_lease(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    now: OffsetDateTime,
) -> Result<AiRunRecord, OrmPublicError> {
    let current = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunRecord>(&lease.run_id.0))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    require_current_lease_epoch(tx, &current, lease).await?;
    let state = persisted_state(&current)?;
    let stored_reference: PrincipalReference =
        serde_json::from_value(current.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if current.session_id != lease.session_id.0
        || current.input_message_id != lease.input_message_id
        || stored_reference != lease.principal_reference
        || current.attempt_id != Some(lease.attempt_id)
        || current.lease_owner.as_deref() != Some(lease.worker_id.as_str())
        || current.lease_generation != lease.lease_generation
        || current.row_version != lease.row_version
        || state != lease.state
        || current.retry_count != i64::from(lease.retry_count)
        || current.latest_checkpoint_id != lease.latest_checkpoint_id
        || current
            .lease_expires_at
            .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(current)
}

pub(crate) fn lease_from_record(record: &AiRunRecord) -> Result<AiRunLease, OrmPublicError> {
    let principal_reference = serde_json::from_value(record.principal_reference.clone())
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let attempt_id = record
        .attempt_id
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let worker_id = record
        .lease_owner
        .clone()
        .filter(|worker| validate_worker_id(worker).is_ok())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let expires_at = record
        .lease_expires_at
        .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if record.lease_generation <= 0 || record.row_version < 0 || record.retry_count < 0 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(AiRunLease {
        run_id: AiRunId(record.id),
        session_id: AiSessionId(record.session_id),
        input_message_id: record.input_message_id,
        principal_reference,
        attempt_id,
        worker_id,
        lease_generation: record.lease_generation,
        lease_expires_at: expires_at,
        row_version: record.row_version,
        state: persisted_state(record)?,
        retry_count: u32::try_from(record.retry_count)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
        latest_checkpoint_id: record.latest_checkpoint_id,
        recovery_epoch_id: record.recovery_epoch_id,
    })
}

pub(super) fn persisted_state(record: &AiRunRecord) -> Result<AiRunState, OrmPublicError> {
    AiRunState::from_persisted(&record.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))
}

pub(crate) fn validate_worker_id(worker_id: &str) -> Result<(), AiError> {
    if worker_id.trim().is_empty()
        || worker_id.len() > MAXIMUM_WORKER_ID_BYTES
        || worker_id.chars().any(char::is_control)
    {
        return Err(AiError::InvalidInput("invalid AI worker ID".to_owned()));
    }
    Ok(())
}

pub(super) fn valid_provider_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= MAXIMUM_PROVIDER_REFERENCE_BYTES
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

pub(super) fn valid_provider_kind(value: &str) -> bool {
    matches!(
        value,
        "openai"
            | "anthropic"
            | "xai"
            | "ollama"
            | "openai_compatible"
            | "local_harness"
            | "chat_completions"
    )
}

pub(crate) fn final_output_checkpoint_hash(
    run_id: AiRunId,
    attempt_id: Uuid,
    lease_generation: i64,
    message_id: Uuid,
    provider_response_id: Option<&str>,
    budget_reservation_id: Uuid,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(run_id.0.as_bytes());
    hasher.update([0]);
    hasher.update(attempt_id.as_bytes());
    hasher.update([0]);
    hasher.update(lease_generation.to_be_bytes());
    hasher.update([0]);
    hasher.update(message_id.as_bytes());
    hasher.update([0]);
    if let Some(response_id) = provider_response_id {
        hasher.update(response_id.as_bytes());
    }
    hasher.update([0]);
    hasher.update(budget_reservation_id.as_bytes());
    hex::encode(hasher.finalize())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn coordinator_checkpoint_hash(
    run_id: AiRunId,
    attempt_id: Uuid,
    lease_generation: i64,
    checkpoint_id: Uuid,
    kind: &str,
    provider_kind: &str,
    provider_model: &str,
    provider_response_id: Option<&str>,
    budget_reservation_id: Uuid,
    protected_state: &serde_json::Value,
) -> Result<String, AiError> {
    let provider_kind_hash_value = match provider_kind {
        "openai" => "open_ai",
        "openai_compatible" => "open_ai_compatible",
        "anthropic" | "xai" | "ollama" | "local_harness" | "chat_completions" => provider_kind,
        _ => return Err(AiError::PersistenceFailed),
    };
    let protected_state_hash = hex::encode(Sha256::digest(
        serde_json::to_vec(protected_state).map_err(|_| AiError::PersistenceFailed)?,
    ));
    let redacted = serde_json::json!({
        "checkpointId": checkpoint_id,
        "runId": run_id.0,
        "attemptId": attempt_id,
        "leaseGeneration": lease_generation,
        "kind": kind,
        // Preserve the Serde representation used by the original 0.6.0
        // checkpoint writer, while persistence/configuration use `as_str()`.
        "providerKind": provider_kind_hash_value,
        "providerModel": provider_model,
        "providerResponseId": provider_response_id,
        "budgetReservationId": budget_reservation_id,
        "protectedStateHash": protected_state_hash,
    });
    let encoded = serde_json::to_vec(&redacted).map_err(|_| AiError::PersistenceFailed)?;
    Ok(hex::encode(Sha256::digest(encoded)))
}

pub(super) fn valid_safe_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= MAXIMUM_SAFE_CODE_BYTES
        && code.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'_' | b'-' | b'.' | b':')
        })
}

pub(crate) fn canonical_second(value: OffsetDateTime) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(value.unix_timestamp())
        .expect("an existing OffsetDateTime timestamp remains representable")
}

/// Bounded jittered exponential backoff for retryable transaction conflicts.
///
/// Spreads concurrent workers across `[base, 2 * base]` microseconds (1–2 ms on
/// retry 0 up to 16–32 ms on retry >= 4) so competing transactions do not
/// immediately collide again in lockstep.
pub(super) fn retry_backoff_delay(retry: usize) -> std::time::Duration {
    static JITTER_COUNTER: AtomicU64 = AtomicU64::new(0x9e37_79b9_7f4a_7c15);

    let shift = retry.min(4) as u32;
    let base_micros = 1_000_u64 << shift;
    let mut mixed = JITTER_COUNTER
        .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
        .wrapping_add((retry as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9));
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    mixed ^= mixed >> 31;
    let jitter_micros = mixed % (base_micros + 1);
    std::time::Duration::from_micros(base_micros + jitter_micros)
}

/// Runs one state-machine transaction, retrying the whole callback when the
/// database classifies the failure as retryable (SQLite busy, PostgreSQL
/// serialization failure or deadlock).
///
/// `attempt` must build a fresh transaction each time. Every callback in this
/// crate re-reads and re-validates its fence inside the transaction, so a
/// retry can never act on state observed by an aborted attempt.
#[allow(
    clippy::result_large_err,
    reason = "the retry helper matches the original ORM failure and returns it by value if the operation cannot retry"
)]
pub(crate) async fn retry_transaction<T, F, Fut>(
    maximum_retries: usize,
    mut attempt: F,
) -> Result<T, TransactionError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, TransactionError>>,
{
    let mut retry = 0;
    loop {
        match attempt().await {
            Err(TransactionError::Retryable(_)) if retry < maximum_retries => {
                tokio::time::sleep(retry_backoff_delay(retry)).await;
                retry += 1;
            }
            outcome => return outcome,
        }
    }
}

/// Serialization-retry bound for services without their own retry limit.
pub(crate) const DEFAULT_TRANSACTION_RETRIES: usize = 8;

/// Builds an `IntFilter` selecting timestamps at or before `timestamp`.
///
/// ORM integer filters carry `i32` values. After 2038 the predicate cannot be
/// expressed, so the filter is omitted and the caller's in-memory check
/// remains authoritative instead of the scan failing.
pub(crate) fn timestamp_at_or_before(timestamp: i64) -> Option<IntFilter> {
    i32::try_from(timestamp).ok().map(|timestamp| IntFilter {
        lte: Some(timestamp),
        ..Default::default()
    })
}
