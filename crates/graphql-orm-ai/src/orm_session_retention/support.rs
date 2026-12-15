use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{BoundedMutationOutcome, MutationLimit, SetDeleteEntity};
use uuid::Uuid;

use super::native_checkpoints;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentRecord, AiContextCheckpointRecord,
    AiMessageBlockRecord, AiSessionEventRecord, AiSessionRecord, AiSessionTitleMutationRecord,
    AiSessionTriageRecord, AiSessionVisitRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaiterRecord,
};
use crate::{AiError, AiOrmBackend};

pub(super) const MAXIMUM_RETENTION_SECONDS: i64 = 315_576_000;
pub(super) const RUN_CHECKPOINT_RETENTION_POLICY: &str =
    "graphql_orm_ai.run_checkpoint.retention_purge";

/// The checkpoint of an approval wait that released its provider session. The
/// age-based phase does not select it and keeps the turn it refers to.
pub(super) const PARKED_APPROVAL_WAIT_KIND: &str = "approval_wait_parked";

pub(super) const PROTECTED_RUN_CHECKPOINT_KINDS: [&str; 8] = [
    "provider_turn_persisted",
    "tool_batch_persisted",
    "supervised_tool_batch_persisted",
    "automatic_mutation_batch_persisted",
    "subscription_wait_parked",
    "subscription_wait_adopted",
    native_checkpoints::SOURCE,
    native_checkpoints::OUTCOME,
];
pub(super) const MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS: i64 = 5_000;
pub(super) const MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS: i64 = 5_000;
pub(super) const MAXIMUM_SESSION_VISIT_DELETES_PER_PASS: i64 = 5_000;
const MAXIMUM_RETENTION_QUERY_PAGE: i64 = 100;
pub(super) const RETENTION_BATCH_SIZE: usize = 200;

// Opt internal retention-managed tables into bounded single-statement set
// deletes (`MutationContext::delete_keys_set_bounded`). None of these tables
// declare foreign-key cascades, SET NULL/SET DEFAULT foreign keys, triggers,
// append-only policies, or generated search indexes, and every retention
// delete runs inside a `TransactionMode::StateMachine` transaction.
impl SetDeleteEntity<AiOrmBackend> for AiAttachmentArtifactRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiAttachmentRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiContextCheckpointRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiMessageBlockRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSessionEventRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSessionTitleMutationRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSessionTriageRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSessionVisitRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSubscriptionWaitAdoptionRecord {}
impl SetDeleteEntity<AiOrmBackend> for AiSubscriptionWaiterRecord {}

pub(super) async fn delete_ids_exact<T>(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    ids: &[Uuid],
) -> Result<(), OrmPublicError>
where
    T: SetDeleteEntity<AiOrmBackend, Key = Uuid>,
{
    for chunk in ids.chunks(RETENTION_BATCH_SIZE) {
        let expected = u32::try_from(chunk.len())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let limit = MutationLimit::new(expected)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        match tx
            .delete_keys_set_bounded::<T>(chunk, limit)
            .await
            .map_err(OrmPublicError::from)?
        {
            BoundedMutationOutcome::Applied { affected } if affected == expected => {}
            _ => return Err(OrmPublicError::new(OrmErrorCode::InternalError)),
        }
    }
    Ok(())
}

pub(super) struct BoundedRetentionRows<T> {
    pub(super) rows: Vec<T>,
    pub(super) overflowed: bool,
}

macro_rules! bounded_retention_rows {
    ($tx:expr, $record:ty, $filter:expr, $maximum:expr, $page_size:expr) => {{
        let maximum = $maximum;
        let capacity = maximum
            .checked_add(1)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let page_size = usize::try_from($page_size)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if page_size == 0 {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        let mut rows: Vec<$record> = Vec::with_capacity(capacity.min(page_size));
        let mut last_id: Option<uuid::Uuid> = None;
        let overflowed = loop {
            let remaining = capacity
                .checked_sub(rows.len())
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            if remaining == 0 {
                break true;
            }
            let requested = remaining.min(page_size);
            let requested_i64 = i64::try_from(requested)
                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
            let query = $tx.query::<$record>().filter($filter);
            let query = if let Some(after_id) = last_id {
                query
                    .after_primary_key(&[graphql_orm::graphql::orm::SqlValue::Uuid(after_id)])
                    .map_err(OrmPublicError::from)?
            } else {
                query
            };
            let page = query
                .internal_limit(requested_i64)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            let page_len = page.len();
            if let Some(last) = page.last() {
                last_id = Some(last.id);
            }
            rows.extend(page);
            if rows.len() > maximum {
                break true;
            }
            if page_len < requested {
                break false;
            }
        };
        $crate::orm_session_retention::support::BoundedRetentionRows { rows, overflowed }
    }};
}
pub(super) use bounded_retention_rows;

/// Loads rows matching a slice of parent IDs in fixed-size `in_list` chunks,
/// paging each chunk by primary key and enforcing one combined `maximum` with
/// exact `+ 1` lookahead across all chunks.
///
/// The caller must pass deduplicated parent IDs so chunks are disjoint.
macro_rules! bounded_retention_rows_for_ids {
    ($tx:expr, $record:ty, $ids:expr, $make_filter:expr, $maximum:expr, $page_size:expr) => {{
        let maximum: usize = $maximum;
        let mut all_rows: Vec<$record> = Vec::new();
        let mut overflowed = false;
        let make_filter = $make_filter;
        for chunk in ($ids).chunks($crate::orm_session_retention::support::RETENTION_BATCH_SIZE) {
            let remaining = maximum
                .checked_sub(all_rows.len())
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            let batch = $crate::orm_session_retention::support::bounded_retention_rows!(
                $tx,
                $record,
                make_filter(chunk.to_vec()),
                remaining,
                $page_size
            );
            all_rows.extend(batch.rows);
            if batch.overflowed || all_rows.len() > maximum {
                overflowed = true;
                break;
            }
        }
        $crate::orm_session_retention::support::BoundedRetentionRows {
            rows: all_rows,
            overflowed,
        }
    }};
}
pub(super) use bounded_retention_rows_for_ids;

/// Loads the readable attempts that the given checkpoints name, by id.
macro_rules! checkpoint_attempts {
    ($tx:expr, $checkpoints:expr) => {{
        let attempt_ids = $checkpoints
            .into_iter()
            .map(|checkpoint| checkpoint.attempt_id)
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut attempts = std::collections::HashMap::with_capacity(attempt_ids.len());
        for chunk in
            attempt_ids.chunks($crate::orm_session_retention::support::RETENTION_BATCH_SIZE)
        {
            let rows = $tx
                .query::<$crate::persistence::AiRunAttemptRecord>()
                .filter($crate::persistence::AiRunAttemptRecordWhereInput {
                    id: Some(UuidFilter {
                        in_list: Some(chunk.to_vec()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(
                    i64::try_from(chunk.len())
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                )
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            attempts.extend(rows.into_iter().map(|attempt| (attempt.id, attempt)));
        }
        attempts
    }};
}
pub(super) use checkpoint_attempts;

pub(super) fn retention_query_page_size(database: &Database<AiOrmBackend>) -> Result<i64, AiError> {
    let configured = database
        .pagination_config()
        .max_limit
        .unwrap_or(MAXIMUM_RETENTION_QUERY_PAGE);
    let page_size = configured.min(MAXIMUM_RETENTION_QUERY_PAGE);
    if page_size <= 0 {
        return Err(AiError::InvalidConfiguration(
            "database pagination maximum must permit bounded retention reads".to_owned(),
        ));
    }
    Ok(page_size)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToolPayloadRetentionMode {
    DeletingSession,
    ExpiredRaw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ProviderSessionCleanupOutcome {
    Absent,
    Requested,
    Blocked,
}

pub(super) struct SessionCandidatePage {
    pub(super) sessions: Vec<AiSessionRecord>,
    pub(super) next_cursor: Option<String>,
}

pub(super) enum RawCheckpointPurgeOutcome {
    NotApplicable,
    Noop,
    Blocked,
    Deleted(usize),
}

pub(super) enum DeletingRunCheckpointPurgeOutcome {
    Verified { deleted: usize },
    Blocked,
}

pub(super) enum SessionPruneOutcome {
    NotReady,
    Conflict,
    Noop {
        messages_blocked: usize,
        proposal_payload_purge_blocked: bool,
        tool_payload_purge_blocked: bool,
        raw_payload_purge_blocked: bool,
        attachment_cleanup_blocked: bool,
        run_checkpoint_purge_ready: bool,
        run_checkpoint_purge_blocked: bool,
    },
    Changed {
        live_delta_events_deleted: usize,
        deleting_session_events_deleted: usize,
        deleting_session_inbox_payloads_purged: usize,
        deleting_session_context_checkpoints_deleted: usize,
        context_checkpoints_invalidated: usize,
        proposal_payloads_purged: usize,
        proposal_payload_purge_blocked: bool,
        deleting_tool_payloads_purged: usize,
        deleting_approval_payloads_purged: usize,
        expired_tool_payloads_purged: usize,
        expired_approval_payloads_purged: usize,
        tool_payload_purge_blocked: bool,
        raw_payload_purge_blocked: bool,
        attachment_cleanups_requested: usize,
        attachments_deleted: usize,
        attachment_artifact_cleanups_requested: usize,
        attachment_artifacts_deleted: usize,
        attachment_cleanup_blocked: bool,
        messages_purged: usize,
        blocks_deleted: usize,
        messages_blocked: usize,
        run_checkpoint_references_cleared: usize,
        run_checkpoint_purge_ready: bool,
        run_checkpoint_purge_blocked: bool,
    },
}

pub(super) fn add_count(current: u32, amount: usize) -> Result<u32, AiError> {
    current
        .checked_add(u32::try_from(amount).map_err(|_| AiError::PersistenceFailed)?)
        .ok_or(AiError::PersistenceFailed)
}
