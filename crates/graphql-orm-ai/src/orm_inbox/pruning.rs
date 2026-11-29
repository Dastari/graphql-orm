//! Bounded pruning of retained inbox event prefixes.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::OrmAiInboxPruningService;
use crate::orm_configuration::scope_key;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::retry_transaction;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiInboxEventRecord, AiInboxEventRecordWhereInput, AiInboxStreamRecord,
    AiInboxStreamRecordWhereInput, AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput,
    CreateAiAuditEventRecordInput, UpdateAiInboxStreamRecordInput,
};
use crate::{AiError, AiInboxPruningReport, AiInboxPruningService, AiScope};

impl OrmAiInboxPruningService {
    async fn candidates(&self) -> Result<Vec<AiInboxStreamRecord>, AiError> {
        let limit = self.limits.maximum_streams as i64;
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiInboxStreamRecord>()
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)
    }

    async fn prune_stream(
        &self,
        candidate: AiInboxStreamRecord,
        now: i64,
    ) -> Result<PruneStreamOutcome, AiError> {
        let event_limit = self.limits.maximum_events_per_stream as i64;
        retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiInboxStreamRecord>(&candidate.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if current.row_version != candidate.row_version {
                            return Ok(PruneStreamOutcome::Conflict);
                        }
                        validate_stream(&current)?;
                        let rows = tx
                            .query::<AiInboxEventRecord>()
                            .filter(AiInboxEventRecordWhereInput {
                                principal_kind: Some(StringFilter {
                                    eq: Some(current.principal_kind.clone()),
                                    ..Default::default()
                                }),
                                principal_subject: Some(StringFilter {
                                    eq: Some(current.principal_subject.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(event_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if rows.is_empty() {
                            if current.minimum_retained_sequence
                                != current.stream_head.saturating_add(1)
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            return Ok(PruneStreamOutcome::Noop);
                        }

                        let mut policies = BTreeMap::<String, AiRetentionPolicyRecord>::new();
                        let mut policy_versions = BTreeSet::new();
                        let mut delete_ids = Vec::new();
                        let mut expected_sequence = current.minimum_retained_sequence;
                        let mut not_ready = false;
                        for row in rows {
                            if row.principal_kind != current.principal_kind
                                || row.principal_subject != current.principal_subject
                                || row.sequence != expected_sequence
                                || row.sequence > current.stream_head
                                || !matches!(
                                    (&row.protected_payload, row.payload_purged_at),
                                    (Some(_), None) | (None, Some(_))
                                )
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            expected_sequence = expected_sequence
                                .checked_add(1)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let captured_scope = AiScope {
                                kind: row.scope_kind.clone(),
                                id: row.scope_id.clone(),
                                tenant_id: row.tenant_id.clone(),
                            };
                            if row.scope_key != scope_key(&captured_scope) {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let policy = if let Some(policy) = policies.get(&row.scope_key) {
                                policy.clone()
                            } else {
                                let found = tx
                                    .query::<AiRetentionPolicyRecord>()
                                    .filter(AiRetentionPolicyRecordWhereInput {
                                        scope_key: Some(StringFilter {
                                            eq: Some(row.scope_key.clone()),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    })
                                    .internal_limit(2)
                                    .fetch_all()
                                    .await
                                    .map_err(OrmPublicError::from)?;
                                if found.len() > 1 {
                                    return Err(OrmPublicError::new(
                                        OrmErrorCode::AuthorizationMisconfigured,
                                    ));
                                }
                                let Some(policy) = found.into_iter().next() else {
                                    not_ready = true;
                                    break;
                                };
                                if !valid_retention_policy(&policy, &captured_scope, &row.scope_key)
                                {
                                    not_ready = true;
                                    break;
                                }
                                policies.insert(row.scope_key.clone(), policy.clone());
                                policy
                            };
                            let retention_seconds = policy
                                .inbox_event_retention_seconds
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let minimum_events = policy
                                .inbox_minimum_events
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            let newest_deletable =
                                current.stream_head.saturating_sub(minimum_events);
                            let cutoff = now
                                .checked_sub(retention_seconds)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                            if row.sequence > newest_deletable || row.created_at > cutoff {
                                break;
                            }
                            policy_versions.insert(format!("{}:{}", policy.id, policy.row_version));
                            delete_ids.push(row.id);
                        }
                        if delete_ids.is_empty() {
                            return Ok(if not_ready {
                                PruneStreamOutcome::NotReady
                            } else {
                                PruneStreamOutcome::Noop
                            });
                        }
                        let deleted = delete_ids.len();
                        let new_minimum =
                            current
                                .minimum_retained_sequence
                                .checked_add(i64::try_from(deleted).map_err(|_| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?)
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let updated = tx
                            .compare_and_swap::<AiInboxStreamRecord>(
                                &current.id,
                                current.row_version,
                                AiInboxStreamRecordWhereInput {
                                    principal_kind: Some(StringFilter {
                                        eq: Some(current.principal_kind.clone()),
                                        ..Default::default()
                                    }),
                                    principal_subject: Some(StringFilter {
                                        eq: Some(current.principal_subject.clone()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiInboxStreamRecordInput {
                                    minimum_retained_sequence: Some(new_minimum),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                            return Ok(PruneStreamOutcome::Conflict);
                        }
                        for id in delete_ids {
                            if !tx
                                .delete_by_id::<AiInboxEventRecord>(&id)
                                .await
                                .map_err(OrmPublicError::from)?
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                        }
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: "system".to_owned(),
                            actor_subject: "inbox-retention".to_owned(),
                            action: "prune_inbox_events".to_owned(),
                            resource_kind: "ai_inbox_stream".to_owned(),
                            resource_reference: current.id.to_string(),
                            outcome: "allowed".to_owned(),
                            reason_code: "retention_prefix_expired".to_owned(),
                            correlation_id: Uuid::new_v4().to_string(),
                            causation_id: None,
                            policy_version: Some(policy_version_hash(&policy_versions)),
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(PruneStreamOutcome::Pruned(deleted))
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

#[async_trait]
impl AiInboxPruningService for OrmAiInboxPruningService {
    async fn prune_inbox_events(&self) -> Result<AiInboxPruningReport, AiError> {
        let candidates = self.candidates().await?;
        let mut report = AiInboxPruningReport {
            streams_scanned: u32::try_from(candidates.len())
                .map_err(|_| AiError::PersistenceFailed)?,
            ..AiInboxPruningReport::default()
        };
        let now = self.clock.now().unix_timestamp();
        for candidate in candidates {
            match self.prune_stream(candidate, now).await? {
                PruneStreamOutcome::Noop => {}
                PruneStreamOutcome::NotReady => report.streams_not_ready += 1,
                PruneStreamOutcome::Conflict => report.streams_conflicted += 1,
                PruneStreamOutcome::Pruned(count) => {
                    report.streams_pruned += 1;
                    report.events_deleted = report.events_deleted.saturating_add(
                        u32::try_from(count).map_err(|_| AiError::PersistenceFailed)?,
                    );
                }
            }
        }
        Ok(report)
    }
}

enum PruneStreamOutcome {
    Noop,
    NotReady,
    Conflict,
    Pruned(usize),
}

fn validate_stream(stream: &AiInboxStreamRecord) -> Result<(), OrmPublicError> {
    if stream.principal_kind.trim().is_empty()
        || stream.principal_subject.trim().is_empty()
        || stream.stream_head < 0
        || stream.minimum_retained_sequence < 1
        || stream.minimum_retained_sequence > stream.stream_head.saturating_add(1)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

fn valid_retention_policy(
    policy: &AiRetentionPolicyRecord,
    scope: &AiScope,
    expected_scope_key: &str,
) -> bool {
    const MINIMUM_RETENTION_SECONDS: i64 = 60;
    const MAXIMUM_RETENTION_SECONDS: i64 = 315_576_000;
    policy.scope_key.as_deref() == Some(expected_scope_key)
        && policy.scope_kind == scope.kind
        && policy.scope_id == scope.id
        && policy.tenant_id == scope.tenant_id
        && policy.inbox_event_retention_seconds.is_some_and(|seconds| {
            (MINIMUM_RETENTION_SECONDS..=MAXIMUM_RETENTION_SECONDS).contains(&seconds)
        })
        && policy
            .inbox_minimum_events
            .is_some_and(|count| (1..=100_000).contains(&count))
}

fn policy_version_hash(versions: &BTreeSet<String>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/inbox-retention-policy-set/v1\0");
    for value in versions {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hex::encode(hash.finalize())
}
