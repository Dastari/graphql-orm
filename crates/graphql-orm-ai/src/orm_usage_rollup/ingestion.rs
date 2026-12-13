use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use uuid::Uuid;

use super::external_record::ValidatedExternalRecord;
use super::validation::validate_scope;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_transaction, principal_identity};
use crate::persistence::{
    AiExternalUsageEntryRecord, AiExternalUsageEntryRecordWhereInput,
    CreateAiExternalUsageEntryRecordInput,
};
use crate::{
    AiError, AiExternalUsageIngestionOutcome, AiExternalUsageIngestionRequest,
    AiExternalUsageIngestionService, AiHarnessDiscoveryService, AiHarnessDriverKind,
    AiHarnessInstanceId, AiInstalledHarnessView, AiScope, MAX_AI_EXTERNAL_USAGE_INGEST_BATCH,
};

const MAXIMUM_INGEST_TRANSACTION_RETRIES: usize = 4;

/// ORM-backed external harness usage ingestion service with server-side
/// per-instance consent verification.
///
/// Resolves only the `provider_instance_id`s referenced by each batch against
/// the host's [`AiHarnessDiscoveryService`] via
/// [`AiHarnessDiscoveryService::resolve_harnesses`], requiring that every
/// referenced instance exists in `scope`, is enabled, matches `harness_kind`,
/// and carries live `usage_access == AiHarnessUsageAccess::Allowed`. Filtering
/// isolates unrelated invalid or duplicate *entries* returned by discovery,
/// while hosts whose `list_harnesses` fails as a whole on an unrelated probe
/// must override [`AiHarnessDiscoveryService::resolve_harnesses`] (implemented
/// on the bundled `LocalHarnessControlPlaneHost` in `graphql-orm-ai-harnesses`
/// `0.4.0+`). Enforces owner-principal tenant isolation, live runtime recovery
/// epochs, atomic batch rollback on payload conflict, and per-scope idempotent
/// `(scope_key, dedupe_key)` deduplication (with bounded retries on concurrent
/// duplicate writes).
///
/// # Trust and concurrency boundaries
///
/// - [`AiHarnessDiscoveryService`] is a **fully trusted host boundary**: its
///   returned snapshots are the authoritative server-side consent source.
/// - Consent verification runs **once before the write transaction** opens. A
///   concurrent consent revocation that completes after verification succeeds
///   and before the transaction commits may still allow that in-flight batch
///   to commit (the standard pre-transaction TOCTOU window). Hosts that need
///   strictly serialized revocation must coordinate around ingestion jobs.
#[derive(Clone)]
pub struct OrmAiExternalUsageIngestionService {
    database: Database<AiOrmBackend>,
    harness_discovery: Arc<dyn AiHarnessDiscoveryService>,
}

impl OrmAiExternalUsageIngestionService {
    /// Creates an external usage ingestion service backed by `database` and
    /// verifying per-instance consent against `harness_discovery`.
    pub fn new(
        database: Database<AiOrmBackend>,
        harness_discovery: Arc<dyn AiHarnessDiscoveryService>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            harness_discovery,
        }
    }

    async fn verify_instance_consents(
        &self,
        owner_principal: &AuthPrincipal,
        scope: &AiScope,
        records: &[ValidatedExternalRecord],
    ) -> Result<(), AiError> {
        let mut required_instances: BTreeSet<(&AiHarnessInstanceId, &AiHarnessDriverKind)> =
            BTreeSet::new();
        let mut requested_id_set: BTreeSet<&str> = BTreeSet::new();
        let mut requested_ids: Vec<AiHarnessInstanceId> = Vec::new();
        for record in records {
            required_instances.insert((&record.provider_instance_id, &record.harness_kind));
            if requested_id_set.insert(record.provider_instance_id.as_str()) {
                requested_ids.push(record.provider_instance_id.clone());
            }
        }

        let harnesses = self
            .harness_discovery
            .resolve_harnesses(owner_principal, scope.clone(), &requested_ids)
            .await?;
        let mut by_instance: BTreeMap<String, AiInstalledHarnessView> = BTreeMap::new();
        for harness in harnesses {
            // Ignore any unrelated harness entries returned by a discovery
            // implementation so an unrelated broken or duplicate entry never
            // blocks ingestion for healthy referenced instances.
            if !requested_id_set.contains(harness.instance_id.as_str()) {
                continue;
            }
            harness.validate()?;
            if by_instance
                .insert(harness.instance_id.clone(), harness)
                .is_some()
            {
                return Err(AiError::InvalidConfiguration(
                    "duplicate harness instance returned by discovery service".to_owned(),
                ));
            }
        }

        for (instance_id, harness_kind) in required_instances {
            let Some(harness) = by_instance.get(instance_id.as_str()) else {
                return Err(AiError::Forbidden);
            };
            if !harness.enabled
                || !harness.usage_access.is_allowed()
                || harness.driver_kind != harness_kind.as_str()
            {
                return Err(AiError::Forbidden);
            }
        }
        Ok(())
    }

    #[allow(
        clippy::result_large_err,
        reason = "distinguishes business outcomes from retryable or conflicting ORM transactions"
    )]
    async fn ingest_once(
        &self,
        scope: AiScope,
        scope_key: String,
        principal_kind: String,
        principal_subject: String,
        records: Vec<ValidatedExternalRecord>,
        in_batch_skipped: usize,
    ) -> Result<Result<AiExternalUsageIngestionOutcome, AiError>, TransactionError> {
        let deterministic_conflict = Arc::new(AtomicBool::new(false));
        let conflict_flag = Arc::clone(&deterministic_conflict);
        let outcome = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let _live = crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let mut inserted_count: usize = 0;
                    let mut duplicate_skipped_count = in_batch_skipped;

                    for record in records {
                        let existing = tx
                            .query::<AiExternalUsageEntryRecord>()
                            .filter(AiExternalUsageEntryRecordWhereInput {
                                scope_key: Some(StringFilter {
                                    eq: Some(scope_key.clone()),
                                    ..Default::default()
                                }),
                                dedupe_key: Some(StringFilter {
                                    eq: Some(record.dedupe_key.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(2)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if let Some(found) = existing.first() {
                            if existing.len() > 1
                                || !record.matches_persisted(
                                    found,
                                    &scope,
                                    &principal_kind,
                                    &principal_subject,
                                )
                            {
                                // Return Err so the transaction rolls back all
                                // earlier inserts in this batch atomically.
                                conflict_flag.store(true, Ordering::Release);
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            duplicate_skipped_count += 1;
                            continue;
                        }

                        tx.insert::<AiExternalUsageEntryRecord>(
                            CreateAiExternalUsageEntryRecordInput {
                                id: Uuid::new_v4(),
                                scope_key: scope_key.clone(),
                                dedupe_key: record.dedupe_key,
                                scope_kind: scope.kind.clone(),
                                scope_id: scope.id.clone(),
                                tenant_id: scope.tenant_id.clone(),
                                principal_kind: principal_kind.clone(),
                                principal_subject: principal_subject.clone(),
                                external_session_id: record.external_session_id,
                                provider_kind: record.provider_kind,
                                harness_kind: record.harness_kind.as_str().to_owned(),
                                provider_instance_id: record
                                    .provider_instance_id
                                    .as_str()
                                    .to_owned(),
                                provider_model: record.provider_model,
                                uncached_input_tokens: record.uncached_input_tokens,
                                cached_input_tokens: record.cached_input_tokens,
                                cache_write_input_tokens: record.cache_write_input_tokens,
                                output_tokens: record.output_tokens,
                                reasoning_output_tokens: record.reasoning_output_tokens,
                                cost_microunits: record.cost_microunits,
                                cache_savings_microunits: record.cache_savings_microunits,
                                recorded_at: record.recorded_at,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        inserted_count += 1;
                    }

                    Ok(AiExternalUsageIngestionOutcome {
                        inserted_count,
                        duplicate_skipped_count,
                    })
                })
            })
            .await;

        match outcome {
            Ok(result) => Ok(Ok(result)),
            Err(_) if deterministic_conflict.load(Ordering::Acquire) => {
                // Transaction already rolled back; do not retry deterministic
                // payload or duplicate-row mismatches.
                Ok(Err(AiError::Conflict))
            }
            Err(error) => Err(error),
        }
    }
}

#[async_trait]
impl AiExternalUsageIngestionService for OrmAiExternalUsageIngestionService {
    async fn ingest_external_usage(
        &self,
        request: AiExternalUsageIngestionRequest,
    ) -> Result<AiExternalUsageIngestionOutcome, AiError> {
        validate_scope(&request.scope)?;
        if let Some(tenant_id) = request.owner_principal.tenant_id()
            && request.scope.tenant_id.as_deref() != Some(tenant_id)
        {
            return Err(AiError::Forbidden);
        }
        if request.records.len() > MAX_AI_EXTERNAL_USAGE_INGEST_BATCH {
            return Err(AiError::InvalidInput(
                "external usage ingestion batch exceeds maximum size".to_owned(),
            ));
        }

        let mut in_batch_skipped: usize = 0;
        let mut unique_records: BTreeMap<String, ValidatedExternalRecord> = BTreeMap::new();
        for raw in request.records {
            let validated = ValidatedExternalRecord::from_input(raw)?;
            match unique_records.get(&validated.dedupe_key) {
                Some(existing) if existing == &validated => {
                    in_batch_skipped += 1;
                }
                Some(_) => {
                    return Err(AiError::Conflict);
                }
                None => {
                    unique_records.insert(validated.dedupe_key.clone(), validated);
                }
            }
        }

        if unique_records.is_empty() {
            return Ok(AiExternalUsageIngestionOutcome {
                inserted_count: 0,
                duplicate_skipped_count: in_batch_skipped,
            });
        }

        let records: Vec<ValidatedExternalRecord> = unique_records.into_values().collect();
        self.verify_instance_consents(&request.owner_principal, &request.scope, &records)
            .await?;

        let scope = request.scope;
        let scope_key = crate::ai_scope_key(&scope);
        let (principal_kind, principal_subject) = principal_identity(&request.owner_principal);
        let principal_subject = principal_subject.to_owned();

        for retry in 0..=MAXIMUM_INGEST_TRANSACTION_RETRIES {
            match self
                .ingest_once(
                    scope.clone(),
                    scope_key.clone(),
                    principal_kind.clone(),
                    principal_subject.clone(),
                    records.clone(),
                    in_batch_skipped,
                )
                .await
            {
                Ok(result) => return result,
                Err(TransactionError::Retryable(_))
                    if retry < MAXIMUM_INGEST_TRANSACTION_RETRIES =>
                {
                    tokio::task::yield_now().await;
                }
                Err(TransactionError::Rejected(ref err) | TransactionError::Failed(ref err))
                    if matches!(
                        err.code,
                        OrmErrorCode::ConstraintViolation | OrmErrorCode::Conflict
                    ) && retry < MAXIMUM_INGEST_TRANSACTION_RETRIES =>
                {
                    // A concurrent duplicate batch may have won the unique
                    // `(scope_key, dedupe_key)` insert between our check and
                    // insert. PostgreSQL reports that as `ConstraintViolation`.
                    // SQL Server's range locks make it a retryable deadlock,
                    // and SQLite locks before the check. Retry so exact
                    // duplicates skip idempotently while payload mismatches
                    // still roll back atomically and fail closed with Conflict.
                    // The loop is bounded (`MAXIMUM_INGEST_TRANSACTION_RETRIES = 4`),
                    // so any non-duplicate constraint error also terminates
                    // cleanly after the bounded retries.
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }
}
