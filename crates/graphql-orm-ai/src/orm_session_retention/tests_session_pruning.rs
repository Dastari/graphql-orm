use std::sync::Arc;

use agql_auth::FixedClock;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, PaginationConfig, TransactionMode,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::SqliteBackend;
use uuid::Uuid;

use super::limits::AiSessionRetentionLimits;
use super::service::OrmAiSessionRetentionService;
use super::support::{RUN_CHECKPOINT_RETENTION_POLICY, SessionPruneOutcome};
use super::tests_support::*;
use crate::persisted_state::{
    AttachmentArtifactCleanupState, AttachmentProcessingState, AttachmentQuarantineState,
};
use crate::persistence::*;
use crate::{
    AiError, AiOrmBackend, AiRunState, AiScope, AiSessionRetentionService, AiSessionService,
};

/// Without a host entity policy the retention worker handle keeps its
/// repository access and its exact maintenance grant, and refuses every
/// GraphQL surface.
#[tokio::test]
async fn retention_worker_without_host_policy_refuses_graphql_surfaces() {
    let database = database().await;
    assert!(database.entity_policy().is_none());
    let service = OrmAiSessionRetentionService::new(
        database,
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );
    let access = |entity: &'static str,
                  policy_key: Option<&'static str>,
                  kind: EntityAccessKind,
                  surface: EntityAccessSurface| {
        let database = service.database.clone();
        async move {
            database
                .can_access_entity(None, entity, policy_key, kind, surface)
                .await
                .expect("access decision")
        }
    };
    for kind in [EntityAccessKind::Read, EntityAccessKind::Write] {
        assert!(
            access(
                "AiSessionRecord",
                None,
                kind,
                EntityAccessSurface::Repository
            )
            .await
        );
    }
    assert!(
        access(
            "AiRunCheckpointRecord",
            Some(RUN_CHECKPOINT_RETENTION_POLICY),
            EntityAccessKind::Write,
            EntityAccessSurface::RetentionMaintenance,
        )
        .await
    );
    for surface in [
        EntityAccessSurface::GraphqlQuery,
        EntityAccessSurface::GraphqlMutation,
        EntityAccessSurface::GraphqlSubscription,
        EntityAccessSurface::GraphqlRelation,
    ] {
        for kind in [EntityAccessKind::Read, EntityAccessKind::Write] {
            assert!(
                !access("AiSessionRecord", None, kind, surface).await,
                "{kind:?} {surface:?}"
            );
        }
    }
}

#[tokio::test]
async fn deleting_session_inbox_and_message_content_precede_shell_finalization() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", false).await;
    seed_inbox_event(&database, &scope, session_id).await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let inbox_pass = service
        .prune_session_content(None)
        .await
        .expect("inbox retention should succeed");
    assert_eq!(inbox_pass.deleting_session_inbox_payloads_purged, 1);
    assert_eq!(inbox_pass.message_contents_purged, 0);
    assert_eq!(inbox_pass.deleting_sessions_finalized, 0);

    let message_pass = service
        .prune_session_content(None)
        .await
        .expect("message retention should succeed");
    assert_eq!(message_pass.deleting_session_inbox_payloads_purged, 0);
    assert_eq!(message_pass.message_contents_purged, 1);
    assert_eq!(message_pass.deleting_sessions_finalized, 0);

    let final_pass = service
        .prune_session_content(None)
        .await
        .expect("session finalization should succeed");
    assert_eq!(final_pass.deleting_sessions_finalized, 1);
    assert_eq!(final_pass.sessions_changed, 1);
    let session = AiSessionRecord::find_by_id(&database, &session_id)
        .await
        .expect("session lookup should succeed")
        .expect("redacted session shell should remain");
    assert_eq!(session.state, "deleted");
    assert!(session.title.is_empty());
    assert!(session.deleted_at.is_some());
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("redacted message metadata should remain");
    assert!(message.protected_preview.is_none());
    assert_eq!(message.block_count, 0);
    assert!(message.content_purged_at.is_some());

    let replay = service
        .prune_session_content(None)
        .await
        .expect("finalized shell should leave the candidate set");
    assert_eq!(replay.sessions_scanned, 0);
    assert_eq!(replay.deleting_sessions_finalized, 0);
}

async fn seed_provider_binding(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    state: &str,
    through_message_sequence: i64,
    claimed_run: Option<Uuid>,
) -> Uuid {
    let id = Uuid::new_v4();
    let claimed = matches!(state, "claimed" | "parked_wait");
    let parked = state == "parked_wait";
    crate::orm_provider_session::AiProviderSessionBindingRecord::insert(
        database,
        crate::orm_provider_session::CreateAiProviderSessionBindingRecordInput {
            id,
            session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "retention-user".to_owned(),
            principal_reference: serde_json::json!({}),
            scope_key: "retention".to_owned(),
            scope_kind: "tenant".to_owned(),
            scope_id: "retention".to_owned(),
            tenant_id: Some("retention".to_owned()),
            provider_kind: "mock".to_owned(),
            provider_profile_id: "retention".to_owned(),
            provider_model: "retention-test".to_owned(),
            registration_fingerprint: "a".repeat(64),
            protocol_version: "test/v1".to_owned(),
            policy_fingerprint: "b".repeat(64),
            cursor_kind: "test.thread".to_owned(),
            cursor_fingerprint: "c".repeat(64),
            installed_offering_fingerprint: None,
            protected_cursor: Some(serde_json::json!({"protected":true})),
            through_message_sequence,
            transcript_fingerprint: "d".repeat(64),
            last_run_id: None,
            last_assistant_message_id: None,
            state: state.to_owned(),
            claimed_run_id: claimed.then_some(claimed_run).flatten(),
            claimed_attempt_id: claimed.then(Uuid::new_v4),
            claimed_run_lease_generation: claimed.then_some(1),
            claim_owner: (state == "claimed").then(|| "worker".to_owned()),
            claim_generation: 1,
            claim_expires_at: (state == "claimed").then_some(now().unix_timestamp() + 60),
            parked_wait_kind: parked.then(|| "approval".to_owned()),
            parked_wait_id: parked.then(Uuid::new_v4),
            park_generation: i64::from(parked),
            parked_source_checkpoint_id: parked.then(Uuid::new_v4),
            parked_source_checkpoint_fingerprint: parked.then(|| "e".repeat(64)),
            parked_checkpoint_id: parked.then(Uuid::new_v4),
            parked_checkpoint_fingerprint: parked.then(|| "f".repeat(64)),
            parked_continuation_fingerprint: parked.then(|| "0".repeat(64)),
            parked_confirmed_at: parked.then_some(now().unix_timestamp() - 10),
            parked_expires_at: parked.then_some(now().unix_timestamp() + 600),
            parked_reclaimed_at: None,
            provider_expires_at: None,
            idle_expires_at: now().unix_timestamp() + 600,
            absolute_expires_at: now().unix_timestamp() + 1_200,
            cleanup_owner: None,
            cleanup_generation: 0,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: 0,
            cleanup_next_attempt_at: None,
            cleanup_reason_code: None,
            provider_absence_observed_at: None,
        },
    )
    .await
    .expect("provider binding should seed");
    id
}

#[tokio::test]
async fn deleting_session_with_a_parked_provider_binding_does_not_abort_the_pass() {
    for host_policy in [false, true] {
        deleting_session_with_a_parked_provider_binding(host_policy).await;
    }
}

/// A host entity policy that grants the repository surface only, as a
/// strict host would. The retention worker must need nothing else.
#[derive(Clone)]
struct RepositoryOnlyHostPolicy;

impl EntityPolicy<AiOrmBackend> for RepositoryOnlyHostPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _context: Option<&'a async_graphql::Context<'_>>,
        _database: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let allowed = surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}

async fn retention_database(host_policy: bool) -> Database<SqliteBackend> {
    let mut database = database().await;
    if host_policy {
        database.set_entity_policy(RepositoryOnlyHostPolicy);
    }
    database
}

async fn deleting_session_with_a_parked_provider_binding(host_policy: bool) {
    let database = retention_database(host_policy).await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let deleting = seed_empty_session(&database, &scope).await;
    let parked_run = Uuid::new_v4();
    seed_run_record(&database, deleting, parked_run, "waiting_approval").await;
    let binding =
        seed_provider_binding(&database, deleting, "parked_wait", 0, Some(parked_run)).await;
    mark_session_deleting(&database, deleting, 10).await;
    let other = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, other, "completed", false).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("a parked binding must not abort the retention pass");
    assert_eq!(report.sessions_scanned, 2);
    assert_eq!(report.deleting_session_provider_cleanups_requested, 1);
    assert_eq!(report.message_contents_purged, 1);
    let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
        &database, &binding,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(binding.state, "cleanup_required");
    assert_eq!(
        binding.cleanup_reason_code.as_deref(),
        Some("owning_session_deleting")
    );
    assert_eq!(binding.last_run_id, Some(parked_run));
    assert!(binding.claimed_run_id.is_none());
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .unwrap()
        .unwrap();
    assert!(message.content_purged_at.is_some());
}

#[tokio::test]
async fn purging_retained_message_content_retires_the_idle_provider_thread() {
    for (state, host_policy) in [
        ("active", false),
        ("claimed", false),
        ("active", true),
        ("claimed", true),
    ] {
        let database = retention_database(host_policy).await;
        let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
        seed_policy(&database, &scope).await;
        let session_id = seed_session(&database, &scope).await;
        let (message_id, _) = seed_message(&database, session_id, "completed", false).await;
        let binding =
            seed_provider_binding(&database, session_id, state, 1, Some(Uuid::new_v4())).await;
        let service = OrmAiSessionRetentionService::new(
            database.clone(),
            Arc::new(FixedClock::new(now())),
            AiSessionRetentionLimits::default(),
        );
        let report = service
            .prune_session_content(None)
            .await
            .expect("retention pass should succeed");
        let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
            &database, &binding,
        )
        .await
        .unwrap()
        .unwrap();
        let message = AiMessageRecord::find_by_id(&database, &message_id)
            .await
            .unwrap()
            .unwrap();
        if state == "active" {
            assert_eq!(report.message_contents_purged, 1);
            assert!(message.content_purged_at.is_some());
            assert_eq!(binding.state, "cleanup_required");
            assert_eq!(
                binding.cleanup_reason_code.as_deref(),
                Some("provider_session_content_purged")
            );
        } else {
            // A thread in use by a run keeps the content until it is idle.
            assert_eq!(report.message_contents_purged, 0, "state={state}");
            assert_eq!(report.messages_blocked, 1, "state={state}");
            assert!(message.content_purged_at.is_none());
            assert_eq!(binding.state, "claimed");
        }
    }
}

#[tokio::test]
async fn expired_delta_and_terminal_message_content_are_pruned_atomically() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", false).await;
    seed_events(&database, session_id).await;
    seed_context_checkpoints(&database, session_id).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("retention pass should succeed");
    assert_eq!(report.sessions_scanned, 1);
    assert_eq!(report.sessions_changed, 1);
    assert_eq!(report.live_delta_events_deleted, 1);
    assert_eq!(report.context_checkpoints_invalidated, 1);
    assert_eq!(report.message_contents_purged, 1);
    assert_eq!(report.message_blocks_deleted, 1);
    assert!(report.next_session_cursor.is_none());

    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message metadata should remain");
    assert!(message.protected_preview.is_none());
    assert_eq!(message.block_count, 0);
    assert_eq!(message.content_purged_at, Some(now().unix_timestamp()));
    let (events, contexts, blocks, audits) = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let events = tx
                    .query::<AiSessionEventRecord>()
                    .filter(AiSessionEventRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .default_order()
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let contexts = tx
                    .query::<AiContextCheckpointRecord>()
                    .filter(AiContextCheckpointRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let blocks = tx
                    .query::<AiMessageBlockRecord>()
                    .filter(AiMessageBlockRecordWhereInput {
                        message_id: Some(UuidFilter {
                            eq: Some(message_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((events, contexts, blocks, audits))
            })
        })
        .await
        .expect("retention results should load");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event_type, "message_queued");
    assert_eq!(events[1].event_type, "run_completed");
    assert!(contexts.is_empty());
    assert!(blocks.is_empty());
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].action, "prune_session_content");

    let session_service = crate::OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(crate::DatabaseManagedContentProtector),
    );
    let gap = session_service
        .session_event_page(&principal(), crate::AiSessionId(session_id), 0, 10)
        .await
        .expect("retention gap should be represented safely");
    assert!(gap.reset_required);
    assert!(gap.events.is_empty());
    assert_eq!(gap.watermark, 3);

    let messages = session_service
        .messages(
            &principal(),
            crate::AiSessionId(session_id),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(10, 100)
            .expect("message page should validate"),
        )
        .await
        .expect("retained message metadata should remain readable");
    assert_eq!(messages.edges.len(), 1);
    assert!(messages.edges[0].node.content_purged);
    assert_eq!(
        messages.edges[0].node.preview,
        "Content removed by retention policy"
    );
    assert_eq!(messages.edges[0].node.block_count, 0);
    assert!(
        session_service
            .message_blocks(&principal(), message_id, None, 10)
            .await
            .expect("purged message block window should remain readable")
            .is_empty()
    );

    let replay = service
        .prune_session_content(None)
        .await
        .expect("retention replay should be idempotent");
    assert_eq!(replay.sessions_changed, 0);
}

#[tokio::test]
async fn overbound_context_set_blocks_ordinary_message_purge_without_partial_invalidation() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", false).await;
    // Two checkpoints against a bound of one. The bound is checked before
    // any checkpoint is read, so the second position is never validated.
    seed_context_checkpoint_positions(&database, session_id, &[1, 2]).await;
    let limits = AiSessionRetentionLimits::new_with_context_checkpoints(10, 10, 1, 10, 100)
        .expect("retention limits should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("overbound retention pass should remain safe");
    assert_eq!(report.context_checkpoints_invalidated, 0);
    assert_eq!(report.message_contents_purged, 0);
    assert_eq!(report.messages_blocked, 1);
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message should remain");
    assert!(message.content_purged_at.is_none());
    assert!(message.protected_preview.is_some());
    let contexts = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiContextCheckpointRecord>()
                    .filter(AiContextCheckpointRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("context rows should load");
    assert_eq!(contexts.len(), 2);
}

#[tokio::test]
async fn deleting_session_cutoff_orders_context_before_events_and_message_content() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let checkpoint_ids = seed_run_checkpoints(&database, run_id, 2).await;
    seed_events(&database, session_id).await;
    seed_context_checkpoints(&database, session_id).await;
    mark_session_deleting(&database, session_id, 30).await;
    let clock = Arc::new(FixedClock::new(now()));
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        clock.clone(),
        AiSessionRetentionLimits::new_with_context_checkpoints(50, 1, 1, 100, 5_000)
            .expect("deleting-session retention limits should validate")
            .with_run_checkpoint_limits(10, 1)
            .expect("run-checkpoint retention limits should validate"),
    );

    let before_cutoff = service
        .prune_session_content(None)
        .await
        .expect("pre-cutoff deleting-session pass should succeed");
    assert_eq!(before_cutoff.deleting_session_events_deleted, 0);
    assert_eq!(
        before_cutoff.deleting_session_context_checkpoints_deleted,
        0
    );
    assert_eq!(before_cutoff.message_contents_purged, 0);
    let retained_message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("pre-cutoff message lookup should succeed")
        .expect("pre-cutoff message should remain durable");
    assert!(retained_message.protected_preview.is_some());

    clock.advance_seconds(31);
    let report = service
        .prune_session_content(None)
        .await
        .expect("expired deleting-session retention pass should succeed");
    assert_eq!(report.sessions_changed, 1);
    assert_eq!(report.live_delta_events_deleted, 0);
    assert_eq!(report.deleting_session_events_deleted, 1);
    assert_eq!(report.deleting_session_context_checkpoints_deleted, 1);
    assert_eq!(report.message_contents_purged, 0);
    assert_eq!(report.message_blocks_deleted, 0);

    // The one context checkpoint is already gone, so the pass that deletes
    // the last event also reaches the message content.
    let content_page = service
        .prune_session_content(None)
        .await
        .expect("post-checkpoint deleting-session retention pass should succeed");
    assert_eq!(content_page.sessions_changed, 1);
    assert_eq!(content_page.deleting_session_events_deleted, 1);
    assert_eq!(content_page.deleting_session_context_checkpoints_deleted, 0);
    assert_eq!(content_page.message_contents_purged, 1);
    assert_eq!(content_page.message_blocks_deleted, 1);
    assert_eq!(
        content_page.deleting_session_run_checkpoint_references_cleared,
        0
    );
    assert_eq!(content_page.deleting_session_run_checkpoints_deleted, 0);

    let first_checkpoint_page = service
        .prune_session_content(None)
        .await
        .expect("first bounded run-checkpoint retention pass should succeed");
    assert_eq!(first_checkpoint_page.sessions_changed, 1);
    assert_eq!(
        first_checkpoint_page.deleting_session_run_checkpoint_references_cleared,
        1
    );
    assert_eq!(
        first_checkpoint_page.deleting_session_run_checkpoints_deleted,
        1
    );
    let run = AiRunRecord::find_by_id(&database, &run_id)
        .await
        .expect("run lookup should succeed")
        .expect("run metadata should remain");
    assert!(run.latest_checkpoint_id.is_none());

    let second_checkpoint_page = service
        .prune_session_content(None)
        .await
        .expect("second bounded run-checkpoint retention pass should succeed");
    assert_eq!(second_checkpoint_page.sessions_changed, 1);
    assert_eq!(
        second_checkpoint_page.deleting_session_run_checkpoint_references_cleared,
        0
    );
    assert_eq!(
        second_checkpoint_page.deleting_session_run_checkpoints_deleted,
        1
    );
    assert_eq!(second_checkpoint_page.deleting_sessions_finalized, 1);

    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("deleting-session message lookup should succeed")
        .expect("message metadata should remain");
    assert!(message.protected_preview.is_none());
    assert_eq!(message.block_count, 0);
    assert_eq!(
        message.content_purged_at,
        Some((now() + time::Duration::seconds(31)).unix_timestamp())
    );
    let (events, context_checkpoints, run_checkpoints, audits) = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let events = tx
                    .query::<AiSessionEventRecord>()
                    .filter(AiSessionEventRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let audits = tx
                    .query::<AiAuditEventRecord>()
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let context_checkpoints = tx
                    .query::<AiContextCheckpointRecord>()
                    .filter(AiContextCheckpointRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                let run_checkpoints = tx
                    .query::<AiRunCheckpointRecord>()
                    .filter(AiRunCheckpointRecordWhereInput {
                        id: Some(UuidFilter {
                            in_list: Some(checkpoint_ids),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok((events, context_checkpoints, run_checkpoints, audits))
            })
        })
        .await
        .expect("deleting-session retention facts should load");
    assert!(events.is_empty());
    assert!(context_checkpoints.is_empty());
    assert!(run_checkpoints.is_empty());
    // One audit per changing pass; the single context checkpoint needs one
    // pass fewer than two did.
    assert_eq!(audits.len(), 7);
    assert_eq!(
        audits
            .iter()
            .filter(|audit| audit.reason_code == "scope_retention_expired")
            .count(),
        1
    );
    assert_eq!(
        audits
            .iter()
            .filter(|audit| audit.reason_code == "session_deletion_retention_expired")
            .count(),
        5
    );
    assert_eq!(
        audits
            .iter()
            .filter(|audit| audit.reason_code == "session_content_dependencies_exhausted")
            .count(),
        1
    );

    let replay = service
        .prune_session_content(None)
        .await
        .expect("deleting-session retention replay should be idempotent");
    assert_eq!(replay.sessions_changed, 0);
    assert_eq!(replay.sessions_scanned, 0);
    assert_eq!(replay.deleting_session_events_deleted, 0);
    assert_eq!(replay.deleting_session_run_checkpoints_deleted, 0);
}

#[tokio::test]
async fn nonterminal_and_attachment_content_remain_blocked() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let first_session = seed_session(&database, &scope).await;
    let (active_message, _) = seed_message(&database, first_session, "running", false).await;
    let second_session = seed_session(&database, &scope).await;
    let (attached_message, _) = seed_message(&database, second_session, "completed", true).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("blocked retention pass should complete safely");
    assert_eq!(report.sessions_scanned, 2);
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.messages_blocked, 2);
    for message_id in [active_message, attached_message] {
        let message = AiMessageRecord::find_by_id(&database, &message_id)
            .await
            .expect("message lookup should succeed")
            .expect("blocked message should remain");
        assert!(message.protected_preview.is_some());
        assert!(message.content_purged_at.is_none());
    }
}

#[tokio::test]
async fn deleting_session_proposal_payloads_precede_message_scrubbing() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let (proposal_id, item_id) = seed_proposal(
        &database,
        &scope,
        session_id,
        run_id,
        "pending_review",
        Some(now().unix_timestamp() - 1),
        true,
    )
    .await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let proposal_pass = service
        .prune_session_content(None)
        .await
        .expect("retention should scrub the expired proposal first");
    assert_eq!(proposal_pass.sessions_changed, 1);
    assert_eq!(proposal_pass.deleting_session_proposal_payloads_purged, 1);
    assert_eq!(proposal_pass.proposal_payload_purges_blocked, 0);
    assert_eq!(proposal_pass.message_contents_purged, 0);
    let proposal = AiProposalRecord::find_by_id(&database, &proposal_id)
        .await
        .expect("proposal lookup should succeed")
        .expect("proposal metadata should remain");
    assert_eq!(proposal.state, "expired");
    assert!(proposal.protected_payload.is_none());
    assert!(proposal.source_references.is_none());
    assert_eq!(proposal.payload_purged_at, Some(now().unix_timestamp()));
    let item =
        AiProposalItemRecord::find_by_id(&database, &item_id.expect("proposal item should exist"))
            .await
            .expect("proposal-item lookup should succeed")
            .expect("proposal-item metadata should remain");
    assert!(item.protected_suggested_value.is_none());
    assert!(item.protected_rationale.is_none());
    assert!(item.source_references.is_none());
    assert!(item.protected_review_value.is_none());
    assert_eq!(item.review_decision.as_deref(), Some("accepted"));
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message should remain");
    assert!(message.protected_preview.is_some());

    let message_pass = service
        .prune_session_content(None)
        .await
        .expect("later retention should scrub message content");
    assert_eq!(message_pass.deleting_session_proposal_payloads_purged, 0);
    assert_eq!(message_pass.message_contents_purged, 1);
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message metadata should remain");
    assert!(message.protected_preview.is_none());
    assert!(message.content_purged_at.is_some());
}

#[tokio::test]
async fn accepted_proposal_blocks_deleting_session_payload_retention() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let (proposal_id, _) = seed_proposal(
        &database, &scope, session_id, run_id, "accepted", None, false,
    )
    .await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("accepted proposal should fail closed without mutation");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.deleting_session_proposal_payloads_purged, 0);
    assert_eq!(report.proposal_payload_purges_blocked, 1);
    assert_eq!(report.message_contents_purged, 0);
    let proposal = AiProposalRecord::find_by_id(&database, &proposal_id)
        .await
        .expect("proposal lookup should succeed")
        .expect("accepted proposal should remain");
    assert!(proposal.protected_payload.is_some());
    assert!(proposal.source_references.is_some());
    assert!(proposal.payload_purged_at.is_none());
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message should remain");
    assert!(message.protected_preview.is_some());
}

#[tokio::test]
async fn proposal_lookahead_blocks_the_whole_deleting_session_set() {
    let database = database()
        .await
        .with_pagination_config(PaginationConfig::explicit_only(1));
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let first = seed_proposal(
        &database, &scope, session_id, run_id, "rejected", None, false,
    )
    .await
    .0;
    let second = seed_proposal(
        &database, &scope, session_id, run_id, "rejected", None, false,
    )
    .await
    .0;
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_proposal_limits(1, 5_000)
        .expect("proposal lookahead limit should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("over-bound proposals should remain closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.proposal_payload_purges_blocked, 1);
    assert_eq!(report.deleting_session_proposal_payloads_purged, 0);
    for proposal_id in [first, second] {
        let proposal = AiProposalRecord::find_by_id(&database, &proposal_id)
            .await
            .expect("proposal lookup should succeed")
            .expect("over-bound proposal should remain");
        assert!(proposal.protected_payload.is_some());
        assert!(proposal.payload_purged_at.is_none());
    }
}

#[tokio::test]
async fn clamped_run_lookahead_cannot_hide_an_unsafe_final_run() {
    let database = database()
        .await
        .with_pagination_config(PaginationConfig::explicit_only(2));
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_empty_session(&database, &scope).await;
    let first_run = Uuid::new_v4();
    let second_run = Uuid::new_v4();
    let unsafe_run = Uuid::new_v4();
    seed_run_record(
        &database,
        session_id,
        first_run,
        AiRunState::Completed.as_str(),
    )
    .await;
    seed_run_record(
        &database,
        session_id,
        second_run,
        AiRunState::Completed.as_str(),
    )
    .await;
    seed_run_record(
        &database,
        session_id,
        unsafe_run,
        AiRunState::Running.as_str(),
    )
    .await;
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_run_checkpoint_limits(2, 10)
        .expect("run lookahead limits should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("over-bound runs should fail closed without deletion");
    assert_eq!(report.deleting_sessions_finalized, 0);
    assert_eq!(report.tool_payload_purges_blocked, 1);
    let session = AiSessionRecord::find_by_id(&database, &session_id)
        .await
        .expect("session lookup should succeed")
        .expect("session shell must remain");
    assert_eq!(session.state, "deleting");
    for run_id in [first_run, second_run, unsafe_run] {
        assert!(
            AiRunRecord::find_by_id(&database, &run_id)
                .await
                .expect("run lookup should succeed")
                .is_some(),
            "no run may be deleted from an incomplete proof set"
        );
    }
}

#[tokio::test]
async fn terminal_waiters_and_adoptions_drain_in_bounded_pages_before_finalization() {
    let database = database()
        .await
        .with_pagination_config(PaginationConfig::explicit_only(10));
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_empty_session(&database, &scope).await;
    let mut final_waiter = Uuid::nil();
    let mut final_adoption = Uuid::nil();
    for index in 0..101 {
        (final_waiter, final_adoption) =
            seed_purged_adopted_waiter(&database, session_id, index).await;
    }
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_run_checkpoint_limits(200, 200)
        .expect("run limits should validate")
        .with_tool_payload_limits(200, 200)
        .expect("tool limits should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let first = service
        .prune_session_content(None)
        .await
        .expect("first waiter cleanup page should succeed");
    assert_eq!(first.deleting_sessions_finalized, 0);
    assert_eq!(first.tool_payload_purges_blocked, 1);

    let mut finalized = false;
    for _ in 0..20 {
        let report = service
            .prune_session_content(None)
            .await
            .expect("bounded waiter cleanup pass should succeed");
        if report.deleting_sessions_finalized == 1 {
            finalized = true;
            break;
        }
    }
    assert!(
        finalized,
        "terminal waiter cleanup must make bounded progress"
    );
    assert!(
        AiSubscriptionWaiterRecord::find_by_id(&database, &final_waiter)
            .await
            .expect("waiter lookup should succeed")
            .is_none()
    );
    assert!(
        AiSubscriptionWaitAdoptionRecord::find_by_id(&database, &final_adoption)
            .await
            .expect("adoption lookup should succeed")
            .is_none()
    );
    let session = AiSessionRecord::find_by_id(&database, &session_id)
        .await
        .expect("session lookup should succeed")
        .expect("redacted session shell should remain");
    assert_eq!(session.state, "deleted");
}

#[tokio::test]
async fn stale_session_candidate_is_reported_only_after_transaction_rollback() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let stale_candidate = AiSessionRecord::find_by_id(&database, &session_id)
        .await
        .expect("candidate lookup should succeed")
        .expect("candidate should exist");
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database,
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let outcome = service
        .prune_session(stale_candidate, now().unix_timestamp(), true)
        .await
        .expect("stale candidate should be a bounded conflict");
    assert!(matches!(outcome, SessionPruneOutcome::Conflict));
}

#[tokio::test]
async fn missing_policy_is_reported_and_keyset_scan_is_bounded() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_session(&database, &scope).await;
    seed_session(&database, &scope).await;
    let service = OrmAiSessionRetentionService::new(
        database,
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::new(1, 10, 10, 10)
            .expect("bounded retention limits should validate"),
    );
    let first = service
        .prune_session_content(None)
        .await
        .expect("first scan page should succeed");
    assert_eq!(first.sessions_scanned, 1);
    assert_eq!(first.sessions_not_ready, 1);
    let cursor = first
        .next_session_cursor
        .expect("another bounded page should remain");
    let second = service
        .prune_session_content(Some(cursor))
        .await
        .expect("second scan page should succeed");
    assert_eq!(second.sessions_scanned, 1);
    assert_eq!(second.sessions_not_ready, 1);
    assert!(second.next_session_cursor.is_none());
    assert!(matches!(
        service.prune_session_content(Some("\n".to_owned())).await,
        Err(AiError::InvalidInput(_))
    ));
    let attachment_limits = AiSessionRetentionLimits::new(1, 10, 10, 10)
        .expect("base retention limits should validate")
        .with_attachment_limit(2)
        .expect("independent attachment limit should validate");
    assert_eq!(attachment_limits.maximum_attachments_per_session(), 2);
    assert!(matches!(
        attachment_limits.with_attachment_limit(0),
        Err(AiError::InvalidConfiguration(_))
    ));
    let artifact_limits = AiSessionRetentionLimits::new(1, 10, 10, 10)
        .expect("base retention limits should validate")
        .with_attachment_artifact_limit(3)
        .expect("independent attachment-artifact limit should validate");
    assert_eq!(
        artifact_limits.maximum_attachment_artifacts_per_session(),
        3
    );
    assert!(matches!(
        artifact_limits.with_attachment_artifact_limit(0),
        Err(AiError::InvalidConfiguration(_))
    ));
    let proposal_limits = AiSessionRetentionLimits::new(1, 10, 10, 10)
        .expect("base retention limits should validate")
        .with_proposal_limits(2, 3)
        .expect("independent proposal limits should validate");
    assert_eq!(proposal_limits.maximum_proposals_per_session(), 2);
    assert_eq!(proposal_limits.maximum_proposal_items_per_session(), 3);
    assert!(matches!(
        proposal_limits.with_proposal_limits(0, 3),
        Err(AiError::InvalidConfiguration(_))
    ));
    let tool_limits = AiSessionRetentionLimits::new(1, 10, 10, 10)
        .expect("base retention limits should validate")
        .with_tool_payload_limits(2, 3)
        .expect("independent tool limits should validate");
    assert_eq!(tool_limits.maximum_tool_calls_per_session(), 2);
    assert_eq!(tool_limits.maximum_approvals_per_session(), 3);
    assert!(matches!(
        tool_limits.with_tool_payload_limits(2, 0),
        Err(AiError::InvalidConfiguration(_))
    ));
}

#[tokio::test]
async fn purge_session_uses_single_statement_set_deletes_per_batch() {
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::graphql::orm::{
        ChangeAction, MutationContext, MutationEvent, MutationHook, MutationPhase,
    };
    use std::sync::{Mutex, OnceLock};

    #[derive(Clone, Default)]
    struct GlobalDeleteSqlRecorder(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for GlobalDeleteSqlRecorder {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.target().split_once("::") == Some(("sqlx", "query"))
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Visitor<'a>(&'a Mutex<Vec<String>>);
            impl tracing::field::Visit for Visitor<'_> {
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "db.statement" && value.trim_start().starts_with("DELETE ") {
                        self.0.lock().unwrap().push(value.to_owned());
                    }
                }
            }
            event.record(&mut Visitor(&self.0));
        }
    }

    static GLOBAL_DELETE_RECORDER: OnceLock<GlobalDeleteSqlRecorder> = OnceLock::new();
    let sql_recorder = GLOBAL_DELETE_RECORDER.get_or_init(|| {
        let recorder = GlobalDeleteSqlRecorder::default();
        let _ = tracing::subscriber::set_global_default(recorder.clone());
        recorder
    });

    type RecordedDeleteHook = (MutationPhase, &'static str, String);

    #[derive(Clone, Default)]
    struct DeleteHookRecorder(Arc<Mutex<Vec<RecordedDeleteHook>>>);

    impl MutationHook<SqliteBackend> for DeleteHookRecorder {
        fn on_mutation<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a mut MutationContext<'_, SqliteBackend>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.action == ChangeAction::Deleted {
                    self.0.lock().unwrap().push((
                        event.phase.clone(),
                        event.table_name,
                        event.id.clone(),
                    ));
                }
                Ok(())
            })
        }
    }

    let mut database = database().await;
    let hook_recorder = DeleteHookRecorder::default();
    database.set_mutation_hook(hook_recorder.clone());
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, _) = seed_message(&database, session_id, "completed", false).await;

    // Add 4 extra blocks so message 1 has 5 blocks total.
    for block_index in 1..5 {
        AiMessageBlockRecord::insert(
            &database,
            CreateAiMessageBlockRecordInput {
                id: Uuid::new_v4(),
                message_id,
                block_index,
                block_kind: "text".to_owned(),
                protected_content: serde_json::json!({"protected": "content"}),
                byte_count: 7,
                line_count: 1,
            },
        )
        .await
        .expect("extra message block should seed");
    }
    AiMessageRecord::update_by_id(
        &database,
        &message_id,
        UpdateAiMessageRecordInput {
            block_count: Some(5),
            ..Default::default()
        },
    )
    .await
    .expect("message block_count should update");

    // Seed a second completed message at sequence 2 so both context
    // checkpoints (through_sequence 1 and 2) validate cleanly.
    let second_message_id = Uuid::new_v4();
    let second_run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: second_run_id,
            session_id,
            input_message_id: second_message_id,
            principal_reference: serde_json::json!({"test": true}),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("second run should seed");
    AiMessageRecord::insert(
        &database,
        CreateAiMessageRecordInput {
            id: second_message_id,
            session_id,
            sequence: 2,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some("retention-user".to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("test-content-hash-2".to_owned()),
            run_id: Some(second_run_id),
            provider_kind: None,
            provider_model: None,
            protected_preview: Some(serde_json::json!({"protected": "preview-2"})),
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(now().unix_timestamp() - 120),
            content_purged_at: None,
        },
    )
    .await
    .expect("second message should seed");
    AiMessageBlockRecord::insert(
        &database,
        CreateAiMessageBlockRecordInput {
            id: Uuid::new_v4(),
            message_id: second_message_id,
            block_index: 0,
            block_kind: "text".to_owned(),
            protected_content: serde_json::json!({"protected": "content-2"}),
            byte_count: 9,
            line_count: 1,
        },
    )
    .await
    .expect("second message block should seed");

    AiSessionRecord::update_by_id(
        &database,
        &session_id,
        UpdateAiSessionRecordInput {
            message_head: Some(2),
            ..Default::default()
        },
    )
    .await
    .expect("session message_head should update");
    seed_events(&database, session_id).await;
    seed_context_checkpoint_positions(&database, session_id, &[1, 2]).await;

    // Seed 3 ready-to-delete attachments, each with 2 ready-to-delete artifacts (6 artifacts total).
    for index in 0..3 {
        let attachment_id = Uuid::new_v4();
        AiAttachmentRecord::insert(
            &database,
            CreateAiAttachmentRecordInput {
                id: attachment_id,
                owner_principal_kind: "user".to_owned(),
                owner_subject: "retention-user".to_owned(),
                session_id,
                message_id: Some(message_id),
                blob_reference: None,
                quarantine_blob_reference: None,
                safe_filename: format!("purged-{index}.txt"),
                declared_mime: Some("text/plain".to_owned()),
                detected_mime: Some("text/plain".to_owned()),
                expected_byte_count: Some(7),
                byte_count: Some(7),
                sha256: Some("0".repeat(64)),
                upload_token_hash: None,
                upload_expires_at: None,
                quarantine_state: AttachmentQuarantineState::Deleted.as_str().to_owned(),
                scan_state: "clean".to_owned(),
                processing_state: AttachmentProcessingState::Complete.as_str().to_owned(),
                processing_expires_at: None,
                cleanup_generation: Some(1),
                cleanup_lease_expires_at: None,
                cleanup_retry_count: Some(0),
                cleanup_next_attempt_at: None,
                scanner_version: Some("test".to_owned()),
                acceptance_policy_version: Some("test".to_owned()),
                rejection_code: None,
                finalized_at: Some(now().unix_timestamp() - 120),
                deleted_at: Some(now().unix_timestamp() - 60),
            },
        )
        .await
        .expect("ready attachment should seed");
        for _ in 0..2 {
            AiAttachmentArtifactRecord::insert(
                &database,
                CreateAiAttachmentArtifactRecordInput {
                    id: Uuid::new_v4(),
                    attachment_id,
                    artifact_kind: "derived_text".to_owned(),
                    blob_reference: None,
                    protected_content: None,
                    detected_mime: Some("text/plain".to_owned()),
                    byte_count: 0,
                    sha256: None,
                    provider_kind: None,
                    provider_profile_id: None,
                    provider_reference: None,
                    provider_expires_at: None,
                    provider_delete_requested_at: None,
                    provider_delete_attempts: None,
                    cleanup_state: Some(
                        AttachmentArtifactCleanupState::Complete.as_str().to_owned(),
                    ),
                    cleanup_generation: Some(1),
                    cleanup_lease_expires_at: None,
                    cleanup_retry_count: Some(0),
                    cleanup_next_attempt_at: None,
                    deleted_at: Some(now().unix_timestamp() - 60),
                },
            )
            .await
            .expect("ready artifact should seed");
        }
    }

    // Seed 3 session title mutations.
    for revision in 1..=3 {
        AiSessionTitleMutationRecord::insert(
            &database,
            CreateAiSessionTitleMutationRecordInput {
                id: Uuid::new_v4(),
                session_id,
                title_hash: format!("hash-{revision}"),
                title_revision: revision,
                actor: "user:retention-user".to_owned(),
            },
        )
        .await
        .expect("title mutation should seed");
    }

    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let sql_start = sql_recorder.0.lock().unwrap().len();
    let mut finalized = 0_u32;
    let mut attachments_deleted = 0_u32;
    let mut artifacts_deleted = 0_u32;
    for _ in 0..6 {
        let report = service
            .prune_session_content(None)
            .await
            .expect("deleting session purge should succeed");
        finalized += report.deleting_sessions_finalized;
        attachments_deleted += report.deleting_session_attachments_deleted;
        artifacts_deleted += report.deleting_session_attachment_artifacts_deleted;
        if finalized > 0 {
            break;
        }
    }
    assert_eq!(finalized, 1);
    assert_eq!(attachments_deleted, 3);
    assert_eq!(artifacts_deleted, 6);

    let statements = sql_recorder.0.lock().unwrap()[sql_start..].to_vec();
    let has_set_delete = |table: &str, count: usize| {
        let placeholders = vec!["?"; count].join(", ");
        let expected_in = format!("IN ({placeholders})");
        statements
            .iter()
            .any(|sql| sql.contains(table) && sql.contains(&expected_in))
    };
    assert!(
        has_set_delete("graphql_orm_ai_message_blocks", 6),
        "6 message blocks should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );
    assert!(
        has_set_delete("graphql_orm_ai_session_events", 3),
        "3 session events should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );
    assert!(
        has_set_delete("graphql_orm_ai_context_checkpoints", 2),
        "2 context checkpoints should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );
    assert!(
        has_set_delete("graphql_orm_ai_attachment_artifacts", 6),
        "6 attachment artifacts should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );
    assert!(
        has_set_delete("graphql_orm_ai_attachments", 3),
        "3 attachments should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );
    assert!(
        has_set_delete("graphql_orm_ai_session_title_mutations", 3),
        "3 title mutations should be deleted in one set-based IN (...) DELETE: {statements:?}"
    );

    // Verify per-database hook order: all 6 attachment artifact deletes
    // complete (including After hooks) before any attachment delete starts.
    let hook_events = hook_recorder.0.lock().unwrap().clone();
    let last_artifact_hook = hook_events
        .iter()
        .rposition(|(_, table, _)| *table == "graphql_orm_ai_attachment_artifacts")
        .expect("artifact delete hooks recorded");
    let first_attachment_hook = hook_events
        .iter()
        .position(|(_, table, _)| *table == "graphql_orm_ai_attachments")
        .expect("attachment delete hooks recorded");
    assert!(
        last_artifact_hook < first_attachment_hook,
        "attachment artifacts must finish deleting before attachments start: {hook_events:?}"
    );
}
