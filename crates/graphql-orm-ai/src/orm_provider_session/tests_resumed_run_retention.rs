//! Retention of a run that another worker resumed after its approval (#1556).
//!
//! The parked turn keeps the generation of the attempt that wrote it, while
//! the run and its tool call carry the one of the attempt that resumed it.

use std::sync::Arc;

use agql_auth::{Clock as _, FixedClock};
use time::Duration;

use super::tests_support::{
    ParkFixture, consume_approval_and_reclaim_lease, parked_wait_fixture,
    persist_approval_wait_graph,
};
use crate::persistence::{
    AiMessageRecord, AiRetentionPolicyRecord, AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord, CreateAiRetentionPolicyRecordInput,
    UpdateAiMessageRecordInput, UpdateAiRunStepRecordInput, UpdateAiSessionRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{
    AiProviderSessionService as _, AiRunCompletion, AiRunState, AiScope, AiSessionRetentionLimits,
    AiSessionRetentionReport, AiSessionRetentionService as _, OrmAiSessionRetentionService,
};

async fn prune(fixture: &ParkFixture, after: Duration) -> AiSessionRetentionReport {
    OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + after)),
        AiSessionRetentionLimits::default(),
    )
    .prune_session_content(None)
    .await
    .unwrap()
}

/// Parks the run for an approval, resumes it with another worker and closes it.
/// The worker before that one may have given its claim back.
async fn closed_resumed_run(claim_given_back: bool) -> ParkFixture {
    let fixture = parked_wait_fixture().await;
    let started = fixture.clock.now().unix_timestamp();
    let lease = &fixture.lease;
    let scope =
        AiScope::new("workspace", "parked-wait-workspace").with_tenant_id("parked-wait-tenant");
    AiRetentionPolicyRecord::insert(
        &fixture.database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(crate::ai_scope_key(&scope)),
            scope_kind: scope.kind,
            scope_id: scope.id,
            tenant_id: scope.tenant_id,
            delta_retention_seconds: 60,
            message_retention_seconds: None,
            raw_payload_retention_seconds: 86_400,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: true,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .unwrap();
    // The fixture starts from a claimed run; its attempt keeps the given ID.
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "INSERT INTO graphql_orm_ai_run_attempts \
             (id, run_id, lease_generation, worker_id, claimed_at) \
             VALUES ('{}', '{}', {}, '{}', {started})",
            lease.attempt_id(),
            lease.run_id().0,
            lease.lease_generation(),
            lease.worker_id(),
        ),
    )
    .await;
    // The database stamps checkpoints; the attempts end after that.
    fixture.clock.advance_seconds(60);
    let parked = fixture
        .service
        .park_for_wait(lease, fixture.request.clone())
        .await
        .unwrap();
    let call_id = persist_approval_wait_graph(&fixture, &parked).await;
    fixture.service.confirm_parked_wait(&parked).await.unwrap();
    if claim_given_back {
        super::tests_support::let_approval_claim_lapse(&fixture).await;
    }
    let resumed = consume_approval_and_reclaim_lease(&fixture, call_id).await;
    let now = fixture.clock.now().unix_timestamp();
    AiToolCallRecord::update_by_id(
        &fixture.database,
        &call_id,
        UpdateAiToolCallRecordInput {
            protected_result: Some(Some(serde_json::json!({"protected": true}))),
            result_classification: Some(Some("public".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::update_by_id(
        &fixture.database,
        &call_id,
        UpdateAiRunStepRecordInput {
            state: Some("completed".to_owned()),
            finished_at: Some(Some(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id)
        .await
        .unwrap()
        .unwrap();
    let resumed_generation = lease.lease_generation() + 1 + i64::from(claim_given_back);
    assert_eq!(call.lease_generation, resumed_generation);
    crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8).unwrap(),
    )
    .finish(
        &resumed,
        AiRunCompletion::new(
            AiRunState::Failed,
            "provider_failed",
            Some("provider_failed".to_owned()),
            None,
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let run = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.lease_generation, resumed_generation);
    // Neither the message nor the provider session is part of these tests.
    AiMessageRecord::update_by_id(
        &fixture.database,
        &run.input_message_id,
        UpdateAiMessageRecordInput {
            content_purged_at: Some(Some(now)),
            block_count: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::seeded_rows::execute(
        &fixture.database,
        "DELETE FROM graphql_orm_ai_provider_session_bindings",
    )
    .await;
    fixture
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_with_a_resumed_run_purges() {
    for claim_given_back in [false, true] {
        let fixture = closed_resumed_run(claim_given_back).await;
        let session_id = fixture.lease.session_id().0;
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session_id,
            UpdateAiSessionRecordInput {
                state: Some("deleting".to_owned()),
                deleted_at: Some(Some(fixture.clock.now().unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut purged = 0;
        for _ in 0..8 {
            let report = prune(&fixture, Duration::minutes(5)).await;
            assert_eq!(report.sessions_failed, 0, "{report:?}");
            purged += report.deleting_session_run_checkpoints_deleted;
        }
        assert_eq!(purged, 2);
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.state, "deleted");
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_with_a_resumed_run_purges_the_approved_turn() {
    for claim_given_back in [false, true] {
        let fixture = closed_resumed_run(claim_given_back).await;
        let mut purged = 0;
        for _ in 0..3 {
            let report = prune(&fixture, Duration::days(2)).await;
            assert_eq!(report.sessions_failed, 0, "{report:?}");
            assert_eq!(report.raw_checkpoint_purges_blocked, 0, "{report:?}");
            purged += report.expired_run_checkpoints_deleted;
        }
        assert_eq!(purged, 1);
        assert!(
            AiRunCheckpointRecord::find_by_id(&fixture.database, &fixture.source_checkpoint.id)
                .await
                .unwrap()
                .is_none()
        );
    }
}
