use super::*;
use crate::{AiDestinationTrust, AiScope};
use graphql_orm::db::ConnectionOptions;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::SqliteBackend;
use std::sync::Arc;
use tokio::sync::Barrier;

async fn fixture() -> (tempfile::TempDir, OrmAiEgressDecisionAudit) {
    let directory = tempfile::tempdir().unwrap();
    let url = format!(
        "sqlite://{}?mode=rwc",
        directory.path().join("audit.sqlite").display()
    );
    let database = Database::<SqliteBackend>::connect_sqlite_with_options(
        url,
        ConnectionOptions::default().max_connections(8),
    )
    .await
    .unwrap();
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "egress-audit-test",
            "Egress audit concurrency",
            crate::AiSchemaModule.entities(),
        )
        .await
        .unwrap();
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .unwrap();
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    (directory, OrmAiEgressDecisionAudit::new(database))
}

fn manifest() -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "synthetic".into(),
        provider_kind: "local_harness".into(),
        model: "synthetic".into(),
        destination: "synthetic-provider".into(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ToolResult,
        scope: AiScope::new("workspace", "synthetic"),
        session_id: None,
        run_id: None,
        sources: vec![],
        estimated_bytes: 32,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "synthetic test".into(),
        retention: "none".into(),
        residency: None,
        policy_version: "v1".into(),
        consent_reference: None,
    }
}

#[tokio::test]
async fn audit_refuses_while_the_store_epoch_is_closed() {
    let (_directory, audit) = fixture().await;
    let manifest = manifest();
    let open = AiEgressDecision::allow(&manifest, "v1", "synthetic-user");
    audit
        .record(&manifest, &open)
        .await
        .expect("a live epoch records the decision");
    crate::orm_runtime_recovery::close_test_epoch(audit.database()).await;
    let closed = AiEgressDecision::allow(&manifest, "v1", "synthetic-user");
    assert!(matches!(
        audit.record(&manifest, &closed).await,
        Err(AiError::RuntimeNotReady)
    ));
    let id = closed.id.0;
    let stored = audit
        .database()
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiEgressEventRecord>()
                    .filter(AiEgressEventRecordWhereInput {
                        id: Some(UuidFilter {
                            eq: Some(id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .fetch_one()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap();
    assert!(
        stored.is_none(),
        "a closed epoch records no egress decision"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_audit_writes_preserve_every_decision() {
    let (_directory, audit) = fixture().await;
    let barrier = Arc::new(Barrier::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let audit = audit.clone();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            let manifest = manifest();
            let decision = AiEgressDecision::allow(&manifest, "v1", "synthetic-user");
            barrier.wait().await;
            let result = audit.record(&manifest, &decision).await;
            (decision.id.0, result)
        });
    }
    let mut failures = 0;
    let mut ids = Vec::new();
    while let Some(result) = tasks.join_next().await {
        let (id, result) = result.unwrap();
        ids.push(id);
        failures += usize::from(result.is_err());
    }
    assert_eq!(
        failures, 0,
        "concurrent audit records must not lose a read-to-write race"
    );
    for id in ids {
        let record = audit
            .database()
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiEgressEventRecord>()
                        .filter(AiEgressEventRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .unwrap();
        assert!(record.is_some(), "every successful audit must be durable");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_exact_replays_remain_idempotent() {
    let (_directory, audit) = fixture().await;
    let manifest = manifest();
    let decision = AiEgressDecision::allow(&manifest, "v1", "synthetic-user");
    let barrier = Arc::new(Barrier::new(16));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let audit = audit.clone();
        let manifest = manifest.clone();
        let decision = decision.clone();
        let barrier = barrier.clone();
        tasks.spawn(async move {
            barrier.wait().await;
            audit.record(&manifest, &decision).await
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.unwrap().unwrap();
    }
    audit.record(&manifest, &decision).await.unwrap();
}

#[tokio::test]
async fn exact_audit_replay_is_idempotent_but_changed_evidence_is_rejected() {
    let (_directory, audit) = fixture().await;
    let mut manifest = manifest();
    let mut decision = AiEgressDecision::allow(&manifest, "v1", "synthetic-user");
    audit.record(&manifest, &decision).await.unwrap();
    audit.record(&manifest, &decision).await.unwrap();
    manifest.estimated_bytes += 1;
    decision.manifest_hash = manifest.stable_hash();
    assert!(matches!(
        audit.record(&manifest, &decision).await,
        Err(AiError::Conflict)
    ));
}
