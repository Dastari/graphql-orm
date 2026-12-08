//! Unit tests for core restore fact collection, paging, row budgets, and deterministic ordering.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::graphql::errors::OrmErrorCode;
use graphql_orm::graphql::orm::{PaginationConfig, TransactionMode};
use graphql_orm::prelude::{Database, SqliteBackend};
use uuid::Uuid;

use super::facts::CollectedRows;
use super::support::{
    MAXIMUM_RESTORE_ROW_BYTES, RESTORE_PAGE_ROWS, RestoreRowBudget, collect_attachment_parents,
    collect_rows,
};
use super::tests_support::{
    database, seed_approval, seed_attachment_session, seed_consent, seed_run,
};
use super::{AiRestoreCollectorLimits, OrmAiRestoreFactCollector};
use crate::persistence::{AiRunRecord, AiSessionRecord, AiSessionRecordWhereInput};
use crate::{
    AiCollectedRestoreFacts, AiExternalEffectState, AiRestoreAuditKind, AiRestoreAuditStatus,
    AiRunState,
};

#[tokio::test]
async fn collector_derives_core_facts_and_fails_closed_for_remaining_audits() {
    let database = database().await;
    seed_run(&database, AiRunState::Running.as_str(), 1_900_000_000).await;
    seed_approval(&database).await;
    seed_consent(&database).await;

    let collector = OrmAiRestoreFactCollector::new(database);
    let first = collector
        .collect("module-fingerprint")
        .await
        .expect("collector should read restored rows");
    let second = collector
        .collect("module-fingerprint")
        .await
        .expect("repeat collection should succeed");

    assert_eq!(first.digest(), second.digest());
    assert_eq!(first.run_count(), 1);
    assert_eq!(
        first.facts().runs[0].external_effect,
        AiExternalEffectState::Uncertain
    );
    assert_eq!(first.pending_approval_count(), 1);
    assert_eq!(first.pending_egress_consent_count(), 1);
    assert_eq!(
        first
            .audit_statuses()
            .get(&AiRestoreAuditKind::RunRecoveryClassification),
        Some(&AiRestoreAuditStatus::Complete)
    );
    assert_eq!(
        first
            .audit_statuses()
            .get(&AiRestoreAuditKind::AttachmentMetadataGraph),
        Some(&AiRestoreAuditStatus::NotImplemented)
    );

    let bound = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&first)
        .expect("collected plan should hash");
    assert_eq!(bound.facts_digest(), first.digest());
    assert_eq!(bound.plan().fatal_issue_count(), 15);
    assert!(bound.plan().issues.iter().any(|issue| {
        issue.code == "AI_RESTORE_AUDIT_INCOMPLETE"
            && issue.resource_ref.as_deref() == Some("attachment_metadata_graph")
    }));
    assert_eq!(
        bound.plan().run_actions[0].disposition,
        crate::AiRestoredRunDisposition::RecoveryRequired
    );

    let missing_statuses = AiCollectedRestoreFacts::new(
        first.facts().clone(),
        BTreeMap::new(),
        first.source_rows_digest().to_owned(),
    )
    .expect("internal incomplete test facts should hash");
    let missing_plan = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&missing_statuses)
        .expect("missing-status plan should hash");
    assert_eq!(missing_plan.plan().fatal_issue_count(), 19);
}

#[tokio::test]
async fn reached_collection_bound_is_fatal_and_never_silent() {
    let database = database().await;
    seed_run(&database, AiRunState::Queued.as_str(), 1_900_000_000).await;
    seed_run(&database, AiRunState::Queued.as_str(), 1_900_000_001).await;
    let limits =
        AiRestoreCollectorLimits::new(1, 1, 1).expect("test collection limits should validate");
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_limits(limits)
        .collect("module-fingerprint")
        .await
        .expect("bounded collector should return explicit incompleteness");

    assert_eq!(collected.run_count(), 0);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::RunRecoveryClassification),
        Some(&AiRestoreAuditStatus::LimitExceeded)
    );
    let plan = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&collected)
        .expect("bounded plan should hash");
    assert!(plan.plan().issues.iter().any(|issue| {
        issue.code == "AI_RESTORE_COLLECTION_LIMIT_EXCEEDED"
            && issue.resource_ref.as_deref() == Some("run_recovery_classification")
    }));
}

#[tokio::test]
async fn malformed_durable_run_state_is_an_invalid_audit() {
    let database = database().await;
    seed_run(&database, "unknown_restore_state", 1_900_000_000).await;
    let collected = OrmAiRestoreFactCollector::new(database)
        .collect("module-fingerprint")
        .await
        .expect("collector should report malformed rows without panicking");

    assert_eq!(collected.run_count(), 0);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::RunRecoveryClassification),
        Some(&AiRestoreAuditStatus::Invalid { count: 1 })
    );
}

#[tokio::test]
async fn retry_scheduled_run_is_never_assumed_pre_effect() {
    let database = database().await;
    seed_run(
        &database,
        AiRunState::RetryScheduled.as_str(),
        1_900_000_000,
    )
    .await;
    let collected = OrmAiRestoreFactCollector::new(database)
        .collect("module-fingerprint")
        .await
        .expect("retry-scheduled row should collect conservatively");

    assert_eq!(
        collected.facts().runs[0].external_effect,
        AiExternalEffectState::Uncertain
    );
    let plan = crate::AiRestoreReconciler::new("module-fingerprint")
        .plan_collected(&collected)
        .expect("conservative plan should hash");
    assert_eq!(
        plan.plan().run_actions[0].disposition,
        crate::AiRestoredRunDisposition::RecoveryRequired
    );
}

#[tokio::test]
async fn host_pagination_cap_cannot_silently_truncate_internal_collection() {
    let database = database()
        .await
        .with_pagination_config(PaginationConfig::explicit_only(1));
    seed_run(&database, AiRunState::Running.as_str(), 1_900_000_000).await;
    seed_run(&database, AiRunState::Running.as_str(), 1_900_000_001).await;
    let limits =
        AiRestoreCollectorLimits::new(10, 10, 10).expect("test collection limits should validate");
    let collected = OrmAiRestoreFactCollector::new(database)
        .with_limits(limits)
        .collect("module-fingerprint")
        .await
        .expect("trusted internal scan should use its own hard bound");

    assert_eq!(collected.run_count(), 2);
    assert_eq!(
        collected
            .audit_statuses()
            .get(&AiRestoreAuditKind::RunRecoveryClassification),
        Some(&AiRestoreAuditStatus::Complete)
    );
}

#[tokio::test]
async fn restore_reads_multiple_pages_and_fails_closed_at_the_row_budget() {
    let database = database().await;
    let count = RESTORE_PAGE_ROWS + 1;
    for _ in 0..count {
        seed_run(&database, AiRunState::Running.as_str(), 1_900_000_000).await;
    }
    let (complete, overflow, over_budget) = database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let mut budget = RestoreRowBudget(MAXIMUM_RESTORE_ROW_BYTES);
                let rows = collect_rows(tx, &mut budget, count, |tx| {
                    tx.query::<AiRunRecord>().default_order()
                })
                .await?;
                let overflow = collect_rows(tx, &mut budget, RESTORE_PAGE_ROWS, |tx| {
                    tx.query::<AiRunRecord>().default_order()
                })
                .await?;
                let over_budget = collect_rows(tx, &mut RestoreRowBudget(1), count, |tx| {
                    tx.query::<AiRunRecord>().default_order()
                })
                .await;
                Ok((rows, overflow, over_budget))
            })
        })
        .await
        .unwrap();
    assert_eq!(complete.len(), count);
    assert_eq!(overflow, complete);
    assert!(matches!(over_budget, Err(error) if error.code == OrmErrorCode::InternalError));
}

#[tokio::test]
async fn restore_budget_refuses_an_oversized_page_before_loading_any_row() {
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::graphql::orm::{EntityAccessSurface, ReadVisibility, RowPolicy};
    use std::any::Any;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct CountReads(Arc<AtomicUsize>);

    impl RowPolicy<SqliteBackend> for CountReads {
        fn read_visibility<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
            Box::pin(async { Ok(ReadVisibility::Unrestricted) })
        }

        fn can_read_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn Any + Send + Sync),
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(true) })
        }

        fn can_write_row<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a Database<SqliteBackend>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessSurface,
            _: &'a (dyn Any + Send + Sync),
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(true) })
        }
    }

    let mut database = database().await;
    for _ in 0..3 {
        let id = seed_run(&database, AiRunState::Running.as_str(), 1_900_000_000).await;
        AiRunRecord::update_by_id(
            &database,
            &id,
            crate::persistence::UpdateAiRunRecordInput {
                principal_reference: Some(serde_json::json!({"subject": "a".repeat(4 * 1024)})),
                ..Default::default()
            },
        )
        .await
        .expect("seed individually small rows whose combined payload is over budget");
    }
    let observed = Arc::new(AtomicUsize::new(0));
    database.set_row_policy(CountReads(observed.clone()));
    let result = database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                collect_rows(tx, &mut RestoreRowBudget(8 * 1024), 3, |tx| {
                    tx.query::<AiRunRecord>().default_order()
                })
                .await
            })
        })
        .await;
    assert!(
        matches!(result, Err(error) if error.public_error().code == OrmErrorCode::InternalError)
    );
    assert_eq!(observed.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn batched_attachment_parents_keep_missing_keys_after_the_first_page() {
    let database = database().await;
    let (session_id, _) = seed_attachment_session(&database).await;
    let ids = (0..RESTORE_PAGE_ROWS)
        .map(|index| Uuid::from_u128(index as u128))
        .chain([session_id, Uuid::from_u128(u128::MAX)])
        .collect::<BTreeSet<_>>();
    let expected_len = ids.len();
    let parents = database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                collect_attachment_parents(
                    tx,
                    &mut RestoreRowBudget(MAXIMUM_RESTORE_ROW_BYTES),
                    ids,
                    |tx, id| {
                        tx.query::<AiSessionRecord>()
                            .filter(AiSessionRecordWhereInput {
                                id: Some(id),
                                ..Default::default()
                            })
                    },
                    |row| row.id,
                )
                .await
            })
        })
        .await
        .unwrap();
    assert_eq!(parents.len(), expected_len);
    assert_eq!(
        parents[&session_id].as_ref().map(|row| row.id),
        Some(session_id)
    );
    assert_eq!(parents[&Uuid::from_u128(u128::MAX)], None);
}

#[tokio::test]
async fn persisted_timestamps_have_a_total_deterministic_order() {
    let database = database().await;
    let lease_started_at = 1_900_000_000;
    seed_run(&database, AiRunState::Running.as_str(), lease_started_at).await;
    seed_run(&database, AiRunState::Running.as_str(), lease_started_at).await;
    // Creation timestamps are generated by the ORM, not the lease fixture.
    let mut persisted = AiRunRecord::query(database.pool())
        .fetch_all()
        .await
        .expect("seeded runs should load");
    persisted.sort_by_key(|run| (run.created_at, run.id));
    let expected = persisted.iter().map(|run| run.id).collect::<Vec<_>>();
    let limits =
        AiRestoreCollectorLimits::new(2, 2, 2).expect("test collection limits should validate");
    let collector = OrmAiRestoreFactCollector::new(database).with_limits(limits);

    let first = collector
        .collect("module-fingerprint")
        .await
        .expect("persisted rows should collect");
    let second = collector
        .collect("module-fingerprint")
        .await
        .expect("repeat persisted-row collection should succeed");

    assert_eq!(
        first
            .facts()
            .runs
            .iter()
            .map(|run| run.run_id.0)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(first.digest(), second.digest());
}

#[tokio::test]
async fn tied_boundary_timestamps_have_a_total_deterministic_order() {
    let database = database().await;
    seed_run(&database, AiRunState::Running.as_str(), 1_900_000_000).await;
    let mut earlier = AiRunRecord::query(database.pool())
        .fetch_all()
        .await
        .expect("seeded run should load")
        .pop()
        .expect("seeded run exists");
    earlier.created_at = 1_900_000_000;
    earlier.id = Uuid::from_u128(1);
    let mut later = earlier.clone();
    later.id = Uuid::from_u128(2);
    let limits =
        AiRestoreCollectorLimits::new(2, 2, 2).expect("test collection limits should validate");
    let collect = |runs| {
        CollectedRows {
            runs,
            approvals: Vec::new(),
            egress_consents: Vec::new(),
            provider_sessions: Vec::new(),
            subscription_waiters: Vec::new(),
            subscription_wait_adoptions: Vec::new(),
            policies: None,
            attachments: None,
        }
        .into_facts("module-fingerprint".to_owned(), limits)
        .expect("complete tied rows should collect")
    };
    let first = collect(vec![later.clone(), earlier.clone()]);
    let second = collect(vec![earlier.clone(), later.clone()]);
    assert_eq!(
        first
            .facts()
            .runs
            .iter()
            .map(|run| run.run_id.0)
            .collect::<Vec<_>>(),
        vec![earlier.id, later.id]
    );
    assert_eq!(first.digest(), second.digest());

    // The timestamp remains the primary key even when ID order disagrees.
    earlier.created_at += 1;
    let chronological = collect(vec![earlier.clone(), later.clone()]);
    assert_eq!(
        chronological
            .facts()
            .runs
            .iter()
            .map(|run| run.run_id.0)
            .collect::<Vec<_>>(),
        vec![later.id, earlier.id]
    );
}
