//! ORM-backed session lifecycle and scope enforcement.

#![cfg(feature = "sqlite")]

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, PrincipalReference,
    ResolvedPrincipal, SessionContext, SystemClock,
};
use async_trait::async_trait;
use futures::StreamExt;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::{Database, PaginationConfig, SqliteBackend};
use graphql_orm_ai::*;
use time::{Duration as TimeDuration, OffsetDateTime};
use uuid::Uuid;

struct AllowAll;

#[async_trait]
impl AiAccessPolicy for AllowAll {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-v1")
    }
}

struct ProtectionPolicy;

#[async_trait]
impl AiContentProtectionPolicyResolver for ProtectionPolicy {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

struct LegacyPreviewProtector;

struct StaticPrincipalResolver {
    principal: AuthPrincipal,
}

#[async_trait]
impl CurrentPrincipalResolver for StaticPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(
            reference.clone(),
            self.principal.clone(),
            OffsetDateTime::now_utc(),
        )
    }
}

#[async_trait]
impl AiContentProtector for LegacyPreviewProtector {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<ProtectedContentEnvelope, ContentProtectionError> {
        let value = if context.entity == "graphql_orm_ai_messages"
            && context.field == "protected_preview"
        {
            let text = value
                .as_str()
                .ok_or(ContentProtectionError::ValidationFailed)?;
            serde_json::json!({"text": text})
        } else {
            value
        };
        DatabaseManagedContentProtector
            .protect(policy, context, value)
            .await
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        envelope: &ProtectedContentEnvelope,
    ) -> Result<serde_json::Value, ContentProtectionError> {
        DatabaseManagedContentProtector
            .open(policy, context, envelope)
            .await
    }
}

fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-1".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

async fn service() -> OrmAiSessionService {
    service_with_protector_and_maximum(
        Arc::new(DatabaseManagedContentProtector),
        PaginationConfig::SECURE_MAX_LIMIT,
    )
    .await
}

async fn service_with_protector(
    content_protector: Arc<dyn AiContentProtector>,
) -> OrmAiSessionService {
    service_with_protector_and_maximum(content_protector, PaginationConfig::SECURE_MAX_LIMIT).await
}

async fn service_with_protector_and_maximum(
    content_protector: Arc<dyn AiContentProtector>,
    maximum_page_limit: i64,
) -> OrmAiSessionService {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open")
        .with_pagination_config(PaginationConfig::explicit_only(maximum_page_limit));
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-session-test-v1",
            "AI session service test",
            module.entities(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply to in-memory SQLite");
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");
    OrmAiSessionService::new(
        database,
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        content_protector,
    )
}

async fn append_title_events(
    service: &OrmAiSessionService,
    owner: &AuthPrincipal,
    session_id: Uuid,
    first_revision: i64,
    count: i64,
) {
    for revision in first_revision..first_revision + count {
        let renamed = service
            .rename_session(
                owner,
                RenameAiSessionInput {
                    session_id,
                    title: format!("Title {}", revision + 1),
                    client_mutation_id: Uuid::new_v4(),
                    expected_title_revision: Some(revision),
                },
            )
            .await
            .expect("title event should commit");
        assert_eq!(renamed.title_revision, revision + 1);
    }
}

async fn collect_session_sequences(
    service: &OrmAiSessionService,
    owner: &AuthPrincipal,
    session_id: Uuid,
    first: i64,
) -> (Vec<i64>, Vec<usize>, i64, String) {
    let mut after = 0;
    let mut sequences = Vec::new();
    let mut page_lengths = Vec::new();
    let mut final_event_type = String::new();
    loop {
        let page = service
            .session_event_page(owner, AiSessionId(session_id), after, first)
            .await
            .expect("session event page should load");
        assert!(!page.reset_required);
        let watermark = page.watermark;
        page_lengths.push(page.events.len());
        for event in page.events {
            after = event.sequence;
            final_event_type = event.event_type;
            sequences.push(after);
        }
        if !page.has_more {
            return (sequences, page_lengths, watermark, final_event_type);
        }
    }
}

fn scope_input() -> AiScopeInput {
    AiScopeInput {
        kind: "collection".to_owned(),
        id: "54".to_owned(),
        tenant_id: Some("tenant-1".to_owned()),
    }
}

fn run_service(sessions: &OrmAiSessionService) -> OrmAiRunService {
    OrmAiRunService::new(
        sessions.database().clone(),
        Arc::new(SystemClock),
        AiRunServiceLimits::new(TimeDuration::minutes(1), TimeDuration::hours(1), 32, 2, 8)
            .expect("run-service limits should validate"),
    )
}

#[tokio::test]
async fn owner_isolation_atomic_send_idempotency_and_windowed_reads() {
    let service = service().await;
    let owner = principal("owner");
    let stranger = principal("stranger");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Research".to_owned()),
            },
        )
        .await
        .expect("owner creates a session");
    assert_eq!(session.stream_head, 0);
    assert!(
        service
            .session(&stranger, AiSessionId(session.id))
            .await
            .expect("cross-owner lookup is safely handled")
            .is_none()
    );

    let client_message_id = Uuid::new_v4();
    let first = service
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Find records containing the example term".to_owned(),
                attachment_ids: vec![],
                client_message_id,
                references: Vec::new(),
            },
        )
        .await
        .expect("message and run are committed atomically");
    let resolved = service
        .session_for_run(&owner, AiRunId(first.run_id))
        .await
        .expect("current owner can resolve run metadata")
        .unwrap();
    assert_eq!(resolved.id, session.id);
    assert_eq!(resolved.state, "active");
    assert!(
        service
            .session_for_run(&stranger, AiRunId(first.run_id))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        service
            .session_for_run(&owner, AiRunId::new())
            .await
            .unwrap()
            .is_none()
    );
    let replay = service
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Find records containing the example term".to_owned(),
                attachment_ids: vec![],
                client_message_id,
                references: Vec::new(),
            },
        )
        .await
        .expect("same idempotency input returns the committed result");
    assert_eq!(first.message_id, replay.message_id);
    assert_eq!(first.run_id, replay.run_id);
    assert!(matches!(
        service
            .send_message(
                &owner,
                SendAiMessageInput {
                    session_id: session.id,
                    text: "Different content".to_owned(),
                    attachment_ids: vec![],
                    client_message_id,
                    references: Vec::new(),
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    let messages = service
        .messages(
            &owner,
            AiSessionId(session.id),
            KeysetConnectionInput {
                last: Some(20),
                ..Default::default()
            }
            .validate(20, 100)
            .expect("valid keyset request"),
        )
        .await
        .expect("bounded message window loads");
    assert_eq!(messages.edges.len(), 1);
    assert_eq!(
        messages.edges[0].node.preview,
        "Find records containing the example term"
    );
    let bootstrap = service
        .conversation_bootstrap(&owner, AiSessionId(session.id), 20, 20, 100)
        .await
        .expect("owner bootstrap should be authoritative");
    assert_eq!(bootstrap.messages.len(), 1);
    assert_eq!(bootstrap.messages[0].id, first.message_id);
    assert_eq!(bootstrap.watermark, bootstrap.session.stream_head);
    assert_eq!(bootstrap.active_runs.len(), 1);
    assert_eq!(bootstrap.active_runs[0].id, first.run_id);
    assert_eq!(bootstrap.active_runs[0].state, "queued");
    assert!(bootstrap.terminal_runs.is_empty());
    assert!(!bootstrap.reset_required);
    let after_bootstrap = service
        .session_event_page(&owner, AiSessionId(session.id), bootstrap.watermark, 100)
        .await
        .expect("replay should begin strictly after the bootstrap watermark");
    assert!(after_bootstrap.events.is_empty());
    assert_eq!(after_bootstrap.watermark, bootstrap.watermark);
    assert!(matches!(
        service
            .conversation_bootstrap(&stranger, AiSessionId(session.id), 20, 20, 100)
            .await,
        Err(AiError::NotFound)
    ));

    let blocks = service
        .message_blocks(&owner, first.message_id, None, 20)
        .await
        .expect("bounded block window loads");
    assert_eq!(blocks.len(), 1);
    assert_eq!(
        blocks[0].content.0["text"],
        "Find records containing the example term"
    );

    let events = service
        .session_event_page(&owner, AiSessionId(session.id), 0, 100)
        .await
        .expect("durable event catch-up loads");
    assert_eq!(events.watermark, 1);
    assert_eq!(events.events.len(), 1);
    assert_eq!(events.events[0].event_type, "message_queued");
    assert_eq!(
        events.events[0].payload.0["runId"],
        first.run_id.to_string()
    );
}

#[tokio::test]
async fn session_event_pages_use_the_snapshotted_watermark_at_the_orm_limit() {
    let service = service().await;
    let owner = principal("event-page-owner");
    let stranger = principal("event-page-stranger");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Initial".to_owned()),
            },
        )
        .await
        .expect("session should create");

    append_title_events(&service, &owner, session.id, 0, 99).await;
    let page_99 = service
        .session_event_page(&owner, AiSessionId(session.id), 0, 100)
        .await
        .expect("99-event page should load");
    assert_eq!(page_99.events.len(), 99);
    assert_eq!(page_99.watermark, 99);
    assert!(!page_99.has_more);

    append_title_events(&service, &owner, session.id, 99, 1).await;
    let page_100 = service
        .session_event_page(&owner, AiSessionId(session.id), 0, 100)
        .await
        .expect("100-event page should load");
    assert_eq!(page_100.events.len(), 100);
    assert_eq!(page_100.watermark, 100);
    assert!(!page_100.has_more);

    append_title_events(&service, &owner, session.id, 100, 1).await;
    let first_101 = service
        .session_event_page(&owner, AiSessionId(session.id), 0, 100)
        .await
        .expect("first 101-event page should load");
    assert_eq!(first_101.events.len(), 100);
    assert_eq!(first_101.watermark, 101);
    assert!(first_101.has_more);
    let last_101 = service
        .session_event_page(&owner, AiSessionId(session.id), 100, 100)
        .await
        .expect("last 101-event page should load");
    assert_eq!(last_101.events.len(), 1);
    assert_eq!(last_101.events[0].sequence, 101);
    assert!(!last_101.has_more);

    append_title_events(&service, &owner, session.id, 101, 244).await;
    let (sequences, page_lengths, watermark, final_event_type) =
        collect_session_sequences(&service, &owner, session.id, 100).await;
    assert_eq!(page_lengths, [100, 100, 100, 45]);
    assert_eq!(sequences, (1..=345).collect::<Vec<_>>());
    assert_eq!(watermark, 345);
    assert_eq!(final_event_type, "session_title_changed");

    append_title_events(&service, &owner, session.id, 345, 1).await;
    let later = service
        .session_event_page(&owner, AiSessionId(session.id), watermark, 100)
        .await
        .expect("the subsequent replay boundary should observe the new event");
    assert_eq!(later.watermark, 346);
    assert_eq!(later.events.len(), 1);
    assert_eq!(later.events[0].sequence, 346);
    assert_eq!(later.events[0].event_type, "session_title_changed");
    assert!(!later.has_more);

    assert!(matches!(
        service
            .session_event_page(&stranger, AiSessionId(session.id), 0, 100)
            .await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        service
            .session_event_page(&owner, AiSessionId(Uuid::new_v4()), 0, 100)
            .await,
        Err(AiError::NotFound)
    ));
}

#[tokio::test]
async fn session_event_pages_follow_a_smaller_orm_maximum() {
    let service =
        service_with_protector_and_maximum(Arc::new(DatabaseManagedContentProtector), 7).await;
    let owner = principal("small-event-page-owner");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Initial".to_owned()),
            },
        )
        .await
        .expect("session should create");
    append_title_events(&service, &owner, session.id, 0, 20).await;

    let (sequences, page_lengths, watermark, _) =
        collect_session_sequences(&service, &owner, session.id, 7).await;
    assert_eq!(page_lengths, [7, 7, 6]);
    assert_eq!(sequences, (1..=20).collect::<Vec<_>>());
    assert_eq!(watermark, 20);
}

#[tokio::test]
async fn terminal_event_at_sequence_101_replays_across_session_and_inbox_pages() {
    let sessions = service().await;
    let owner = principal("terminal-page-owner");
    let session = sessions
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Initial".to_owned()),
            },
        )
        .await
        .expect("session should create");
    let submitted = sessions
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Run a bounded operation".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should queue a run");
    append_title_events(&sessions, &owner, session.id, 0, 99).await;

    let runs = run_service(&sessions);
    let lease = runs
        .claim_next("terminal-page-worker")
        .await
        .expect("run claim should succeed")
        .expect("queued run should be eligible");
    assert_eq!(lease.run_id().0, submitted.run_id);
    let lease = runs.start(&lease).await.expect("run should start");
    runs.finish(
        &lease,
        AiRunCompletion::new(
            AiRunState::RecoveryRequired,
            "provider_completion_ambiguous",
            Some("provider_completion_ambiguous".to_owned()),
            None,
        )
        .expect("recovery completion should validate"),
    )
    .await
    .expect("recovery completion should commit");
    append_title_events(&sessions, &owner, session.id, 99, 244).await;

    let (sequences, page_lengths, watermark, _) =
        collect_session_sequences(&sessions, &owner, session.id, 100).await;
    assert_eq!(page_lengths, [100, 100, 100, 45]);
    assert_eq!(sequences, (1..=345).collect::<Vec<_>>());
    assert_eq!(watermark, 345);
    let terminal_page = sessions
        .session_event_page(&owner, AiSessionId(session.id), 100, 100)
        .await
        .expect("terminal page should load");
    assert_eq!(terminal_page.events[0].sequence, 101);
    assert_eq!(terminal_page.events[0].event_type, "run_recovery_required");
    assert_eq!(terminal_page.events[0].run_id, Some(submitted.run_id));
    assert_eq!(
        terminal_page.events[0].payload.0["state"],
        "recovery_required"
    );

    let inbox = OrmAiInboxService::new(
        sessions.database().clone(),
        Arc::new(StaticPrincipalResolver {
            principal: owner.clone(),
        }),
        Arc::new(AllowAll),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    );
    let mut after = 0;
    let mut inbox_sequences = Vec::new();
    let mut inbox_page_lengths = Vec::new();
    loop {
        let page = inbox
            .inbox_event_page(&owner, after, 100)
            .await
            .expect("inbox page should load");
        assert!(!page.reset_required);
        inbox_page_lengths.push(page.events.len());
        for event in page.events {
            after = event.sequence;
            inbox_sequences.push(after);
            if event.event_type == "run_recovery_required" {
                assert_eq!(event.session_id, session.id);
                assert_eq!(event.payload.0["state"], "recovery_required");
            }
        }
        if !page.has_more {
            // The inbox also contains the session-created notification, while
            // the per-session stream begins with the first message.
            assert_eq!(page.watermark, 346);
            break;
        }
    }
    assert_eq!(inbox_page_lengths, [100, 100, 100, 46]);
    assert_eq!(inbox_sequences, (1..=346).collect::<Vec<_>>());
}

#[tokio::test]
async fn reconnect_replays_terminal_then_switches_live_without_duplication() {
    let sessions = Arc::new(service().await);
    let owner = principal("terminal-reconnect-owner");
    let session = sessions
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Reconnect".to_owned()),
            },
        )
        .await
        .expect("session should create");
    let submitted = sessions
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Start work before disconnect".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should queue");
    let runs = run_service(&sessions);
    let lease = runs
        .claim_next("terminal-reconnect-worker")
        .await
        .expect("run claim should succeed")
        .expect("run should be eligible");
    let lease = runs.start(&lease).await.expect("run should start");
    runs.finish(
        &lease,
        AiRunCompletion::new(
            AiRunState::Failed,
            "provider_failed_closed",
            Some("provider_failed_closed".to_owned()),
            None,
        )
        .expect("failure should validate"),
    )
    .await
    .expect("failure should commit while client is disconnected");

    let subscriptions = OrmAiSubscriptionService::new(
        sessions.clone(),
        Arc::new(StaticPrincipalResolver {
            principal: owner.clone(),
        }),
    )
    .with_reauthorization_interval(std::time::Duration::from_secs(60));
    let mut stream = subscriptions
        .session_events(owner.clone(), AiSessionId(session.id), 1)
        .await
        .expect("subscription should open");
    let terminal = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("terminal replay should not block")
        .expect("stream should yield")
        .expect("terminal replay should succeed");
    let terminal_event = terminal.event.expect("terminal event should replay");
    assert_eq!(terminal_event.sequence, 2);
    assert_eq!(terminal_event.event_type, "run_failed");
    assert_eq!(terminal_event.run_id, Some(submitted.run_id));

    sessions
        .rename_session(
            &owner,
            RenameAiSessionInput {
                session_id: session.id,
                title: "Live after terminal".to_owned(),
                client_mutation_id: Uuid::new_v4(),
                expected_title_revision: Some(0),
            },
        )
        .await
        .expect("live event should commit");
    let live = tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
        .await
        .expect("live handoff should not block")
        .expect("stream should yield")
        .expect("live handoff should succeed");
    let live_event = live.event.expect("live event should be present");
    assert_eq!(live_event.sequence, 3);
    assert_eq!(live_event.event_type, "session_title_changed");
}

#[tokio::test]
async fn messages_read_exact_legacy_object_previews() {
    let service = service_with_protector(Arc::new(LegacyPreviewProtector)).await;
    let owner = principal("legacy-owner");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Legacy preview".to_owned()),
            },
        )
        .await
        .expect("legacy preview session should be created");
    service
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "legacy protected preview".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("legacy preview fixture should persist");

    let messages = service
        .messages(
            &owner,
            AiSessionId(session.id),
            KeysetConnectionInput {
                last: Some(20),
                ..Default::default()
            }
            .validate(20, 100)
            .expect("legacy preview page should validate"),
        )
        .await
        .expect("0.62.0 object preview should remain readable");
    assert_eq!(messages.edges.len(), 1);
    assert_eq!(messages.edges[0].node.preview, "legacy protected preview");
}

#[tokio::test]
async fn owner_rename_is_idempotent_revision_fenced_and_durably_replayed() {
    let service = service().await;
    let owner = principal("rename-owner");
    let stranger = principal("rename-stranger");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: None,
            },
        )
        .await
        .expect("default-title session should be created");
    assert_eq!(session.title, "New chat");
    assert_eq!(session.title_revision, 0);

    let client_mutation_id = Uuid::new_v4();
    let renamed = service
        .rename_session(
            &owner,
            RenameAiSessionInput {
                session_id: session.id,
                title: "  Durable research  ".to_owned(),
                client_mutation_id,
                expected_title_revision: Some(0),
            },
        )
        .await
        .expect("owner rename should commit");
    assert_eq!(renamed.title, "Durable research");
    assert_eq!(renamed.title_revision, 1);
    assert_eq!(renamed.stream_head, 1);

    let replay = service
        .rename_session(
            &owner,
            RenameAiSessionInput {
                session_id: session.id,
                title: "Durable research".to_owned(),
                client_mutation_id,
                expected_title_revision: Some(0),
            },
        )
        .await
        .expect("identical mutation replay should be stable");
    assert_eq!(replay.title_revision, 1);
    assert_eq!(replay.stream_head, 1);

    assert!(matches!(
        service
            .rename_session(
                &owner,
                RenameAiSessionInput {
                    session_id: session.id,
                    title: "Different title".to_owned(),
                    client_mutation_id,
                    expected_title_revision: None,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        service
            .rename_session(
                &owner,
                RenameAiSessionInput {
                    session_id: session.id,
                    title: "Stale title".to_owned(),
                    client_mutation_id: Uuid::new_v4(),
                    expected_title_revision: Some(0),
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        service
            .rename_session(
                &stranger,
                RenameAiSessionInput {
                    session_id: session.id,
                    title: "Cross-owner title".to_owned(),
                    client_mutation_id: Uuid::new_v4(),
                    expected_title_revision: None,
                },
            )
            .await,
        Err(AiError::NotFound)
    ));

    let events = service
        .session_event_page(&owner, AiSessionId(session.id), 0, 10)
        .await
        .expect("rename event should replay");
    assert_eq!(events.events.len(), 1);
    assert_eq!(events.events[0].event_type, "session_title_changed");
    assert_eq!(events.events[0].payload.0["title"], "Durable research");
    assert_eq!(events.events[0].payload.0["titleRevision"], 1);
    assert_eq!(events.events[0].payload.0["actor"], "user");
}

#[tokio::test]
async fn rename_rejects_blank_control_and_oversized_titles() {
    let service = service().await;
    let owner = principal("title-validation-owner");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: None,
            },
        )
        .await
        .expect("session should be created");
    for invalid_title in ["   ".to_owned(), "bad\ntitle".to_owned(), "x".repeat(257)] {
        assert!(matches!(
            service
                .rename_session(
                    &owner,
                    RenameAiSessionInput {
                        session_id: session.id,
                        title: invalid_title,
                        client_mutation_id: Uuid::new_v4(),
                        expected_title_revision: None,
                    },
                )
                .await,
            Err(AiError::InvalidInput(_))
        ));
    }
    assert!(matches!(
        service
            .rename_session(
                &owner,
                RenameAiSessionInput {
                    session_id: session.id,
                    title: "Valid title".to_owned(),
                    client_mutation_id: Uuid::nil(),
                    expected_title_revision: None,
                },
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn archive_restore_and_session_keyset_are_bounded() {
    let service = service().await;
    let owner = principal("owner");
    let first = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("First".to_owned()),
            },
        )
        .await
        .expect("first session");
    let second = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Second".to_owned()),
            },
        )
        .await
        .expect("second session");

    let archived = service
        .archive_session(&owner, AiSessionId(first.id))
        .await
        .expect("archive uses CAS");
    assert_eq!(archived.state, "archived");
    assert!(matches!(
        service
            .send_message(
                &owner,
                SendAiMessageInput {
                    session_id: first.id,
                    text: "cannot send while archived".to_owned(),
                    attachment_ids: vec![],
                    client_message_id: Uuid::new_v4(),
                    references: Vec::new(),
                },
            )
            .await,
        Err(AiError::Conflict)
    ));
    let restored = service
        .restore_session(&owner, AiSessionId(first.id))
        .await
        .expect("restore uses CAS");
    assert_eq!(restored.state, "active");

    let page = service
        .sessions(
            &owner,
            KeysetConnectionInput {
                first: Some(1),
                include_total_count: true,
                ..Default::default()
            }
            .validate(10, 50)
            .expect("valid page"),
        )
        .await
        .expect("session page loads");
    assert_eq!(page.edges.len(), 1);
    assert!(page.page_info.has_next_page);
    assert!(page.page_info.total_count.is_none());

    let full_page = service
        .sessions(
            &owner,
            KeysetConnectionInput {
                first: Some(2),
                ..Default::default()
            }
            .validate(10, 50)
            .expect("valid full page"),
        )
        .await
        .expect("full session page loads");
    let hidden_id = full_page.edges[0].node.id;
    assert!(hidden_id == first.id || hidden_id == second.id);
    assert!(
        service
            .delete_session(&owner, AiSessionId(hidden_id))
            .await
            .expect("delete begins")
    );
    assert!(
        service
            .delete_session(&owner, AiSessionId(hidden_id))
            .await
            .expect("delete replay is idempotent")
    );
    assert!(
        service
            .session(&owner, AiSessionId(hidden_id))
            .await
            .expect("hidden lookup succeeds")
            .is_none()
    );
    let visible_page = service
        .sessions(
            &owner,
            KeysetConnectionInput {
                first: Some(1),
                ..Default::default()
            }
            .validate(10, 50)
            .expect("valid visible page"),
        )
        .await
        .expect("visible session page loads");
    assert_eq!(visible_page.edges.len(), 1);
    assert_ne!(visible_page.edges[0].node.id, hidden_id);
    assert!(!visible_page.page_info.has_next_page);
}

struct SelectionResolver;

#[async_trait]
impl AiSessionExecutionSelectionResolver for SelectionResolver {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        requested: Option<&AiSessionExecutionSelectionInput>,
    ) -> Result<AiSessionExecutionSelection, AiError> {
        let requested = requested.ok_or(AiError::SessionExecutionUnavailable)?;
        if !matches!(
            requested.profile_id.as_str(),
            "codex_app_server" | "grok_acp"
        ) || requested.model != "discovered-model"
        {
            return Err(AiError::SessionExecutionUnavailable);
        }
        AiSessionExecutionSelection::new(
            requested.provider.into(),
            requested.profile_id.clone(),
            requested.model.clone(),
            requested.reasoning_effort,
        )
    }
}

fn requested_selection(
    profile: &str,
    effort: ModelReasoningEffort,
) -> AiSessionExecutionSelectionInput {
    AiSessionExecutionSelectionInput {
        provider: AiSessionProviderKind::LocalHarness,
        profile_id: profile.to_owned(),
        model: "discovered-model".to_owned(),
        reasoning_effort: effort,
    }
}

#[tokio::test]
async fn immutable_selections_route_concurrent_owned_runs_and_reject_stale_leases() {
    let sessions = service()
        .await
        .with_execution_selection_resolver(Arc::new(SelectionResolver));
    let alice = principal("selection-alice");
    let bob = principal("selection-bob");
    let create = |profile, effort| CreateAiSessionInput {
        scope: scope_input(),
        title: None,
        execution_selection: Some(requested_selection(profile, effort)),
    };
    let (first, second) = tokio::join!(
        sessions.create_session(
            &alice,
            create("codex_app_server", ModelReasoningEffort::Ultra)
        ),
        sessions.create_session(&bob, create("grok_acp", ModelReasoningEffort::Low))
    );
    let first = first.expect("first selection");
    let second = second.expect("second selection");
    assert_eq!(
        first
            .execution_selection
            .as_ref()
            .unwrap()
            .reasoning_effort(),
        ModelReasoningEffort::Ultra
    );
    let send = |session_id| SendAiMessageInput {
        session_id,
        text: "Synthetic selection test".to_owned(),
        attachment_ids: vec![],
        client_message_id: Uuid::new_v4(),
        references: Vec::new(),
    };
    assert!(matches!(
        sessions.send_message(&bob, send(first.id)).await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        sessions
            .pin_execution_selection(
                &alice,
                PinAiSessionExecutionSelectionInput {
                    session_id: first.id,
                    execution_selection: requested_selection("grok_acp", ModelReasoningEffort::Low)
                }
            )
            .await,
        Err(AiError::Conflict)
    ));
    let (a, b) = tokio::join!(
        sessions.send_message(&alice, send(first.id)),
        sessions.send_message(&bob, send(second.id))
    );
    let a = a.expect("alice enqueue");
    let b = b.expect("bob enqueue");
    let runs = run_service(&sessions);
    for _ in 0..2 {
        let lease = runs.claim_next("selection-worker").await.unwrap().unwrap();
        let (owner, expected) = if lease.run_id().0 == a.run_id {
            (&alice, first.execution_selection.as_ref().unwrap())
        } else {
            assert_eq!(lease.run_id().0, b.run_id);
            (&bob, second.execution_selection.as_ref().unwrap())
        };
        let reader = OrmAiRunExecutionSelectionReader::new(
            sessions.database().clone(),
            Arc::new(StaticPrincipalResolver {
                principal: owner.clone(),
            }),
            Arc::new(AllowAll),
            Arc::new(SystemClock),
        );
        assert_eq!(&reader.selection_for_run(&lease).await.unwrap(), expected);
        let renewed = runs.start(&lease).await.unwrap();
        assert!(matches!(
            reader.selection_for_run(&lease).await,
            Err(AiError::Conflict)
        ));
        assert_eq!(&reader.selection_for_run(&renewed).await.unwrap(), expected);
        let wrong = OrmAiRunExecutionSelectionReader::new(
            sessions.database().clone(),
            Arc::new(StaticPrincipalResolver {
                principal: principal("different-owner"),
            }),
            Arc::new(AllowAll),
            Arc::new(SystemClock),
        );
        assert!(wrong.selection_for_run(&renewed).await.is_err());
    }
}

#[tokio::test]
async fn selection_admission_cannot_be_bypassed_and_legacy_history_remains_readable() {
    let sessions = service().await;
    let owner = principal("selection-owner");
    let make = |selection| CreateAiSessionInput {
        scope: scope_input(),
        title: None,
        execution_selection: selection,
    };
    assert!(matches!(
        sessions
            .create_session(
                &owner,
                make(Some(requested_selection(
                    "grok_acp",
                    ModelReasoningEffort::Low
                )))
            )
            .await,
        Err(AiError::SessionExecutionUnavailable)
    ));
    let legacy = sessions.create_session(&owner, make(None)).await.unwrap();
    let sessions = sessions.with_execution_selection_resolver(Arc::new(SelectionResolver));
    assert!(
        sessions
            .session(&owner, AiSessionId(legacy.id))
            .await
            .unwrap()
            .is_some()
    );
    assert!(matches!(
        sessions
            .send_message(
                &owner,
                SendAiMessageInput {
                    session_id: legacy.id,
                    text: "Synthetic".to_owned(),
                    attachment_ids: vec![],
                    client_message_id: Uuid::new_v4(),
                    references: Vec::new(),
                }
            )
            .await,
        Err(AiError::SessionExecutionUnbound)
    ));
    assert!(matches!(
        sessions
            .pin_execution_selection(
                &owner,
                PinAiSessionExecutionSelectionInput {
                    session_id: legacy.id,
                    execution_selection: requested_selection("grok_acp", ModelReasoningEffort::Low)
                }
            )
            .await,
        Err(AiError::SessionExecutionUnavailable)
    ));
    assert!(matches!(
        sessions.create_session(&owner, make(None)).await,
        Err(AiError::SessionExecutionUnavailable)
    ));
    assert!(matches!(
        sessions
            .create_session(
                &owner,
                make(Some(requested_selection(
                    "unknown",
                    ModelReasoningEffort::Low
                )))
            )
            .await,
        Err(AiError::SessionExecutionUnavailable)
    ));
    assert!(matches!(
        sessions
            .create_session(
                &owner,
                make(Some(requested_selection(
                    "grok_acp",
                    ModelReasoningEffort::Unspecified
                )))
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
}

struct FallbackSelectionResolver;
#[async_trait]
impl AiSessionExecutionSelectionResolver for FallbackSelectionResolver {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: Option<&AiSessionExecutionSelectionInput>,
    ) -> Result<AiSessionExecutionSelection, AiError> {
        AiSessionExecutionSelection::new(
            ProviderKind::LocalHarness,
            "codex_app_server",
            "different-model",
            ModelReasoningEffort::High,
        )
    }
}
#[tokio::test]
async fn host_resolver_cannot_silently_replace_an_explicit_selection() {
    let sessions = service()
        .await
        .with_execution_selection_resolver(Arc::new(FallbackSelectionResolver));
    assert!(matches!(
        sessions
            .create_session(
                &principal("owner"),
                CreateAiSessionInput {
                    scope: scope_input(),
                    title: None,
                    execution_selection: Some(requested_selection(
                        "grok_acp",
                        ModelReasoningEffort::Low
                    ))
                }
            )
            .await,
        Err(AiError::SessionExecutionUnavailable)
    ));
}

#[tokio::test]
async fn generic_graphql_mutation_uses_the_same_selection_admission() {
    use async_graphql::{EmptySubscription, Request, Schema};
    let sessions: Arc<dyn AiSessionService> = Arc::new(
        service()
            .await
            .with_execution_selection_resolver(Arc::new(SelectionResolver)),
    );
    let schema = Schema::build(AiQueryRoot, AiMutationRoot, EmptySubscription)
        .data(sessions)
        .finish();
    #[cfg(not(graphql_case_pascal))]
    let query = r#"mutation { createAiSession(input:{scope:{kind:"workspace",id:"54",tenantId:"tenant-1"},executionSelection:{provider:LOCAL_HARNESS,profileId:"grok_acp",model:"discovered-model",reasoningEffort:ULTRA}}){executionSelection{provider profileId model reasoningEffort}} }"#;
    #[cfg(graphql_case_pascal)]
    let query = r#"mutation { CreateAiSession(Input:{Scope:{Kind:"workspace",Id:"54",TenantId:"tenant-1"},ExecutionSelection:{Provider:LocalHarness,ProfileId:"grok_acp",Model:"discovered-model",ReasoningEffort:Ultra}}){ExecutionSelection{Provider ProfileId Model ReasoningEffort}} }"#;
    let response = schema
        .execute(Request::new(query).data(principal("graphql-owner")))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let response = schema
        .execute(
            Request::new(query.replace("discovered-model", "unadmitted-model"))
                .data(principal("graphql-owner")),
        )
        .await;
    assert_eq!(response.errors.len(), 1);
    assert_eq!(
        response.errors[0].extensions.as_ref().unwrap().get("code"),
        Some(&async_graphql::Value::from(
            "AI_SESSION_EXECUTION_UNAVAILABLE"
        ))
    );
}

struct ChangeInboxDuringList {
    sessions: Arc<OrmAiSessionService>,
    owner: AuthPrincipal,
    session_id: Uuid,
    remaining: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl AiAccessPolicy for ChangeInboxDuringList {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        if matches!(action, AiSessionAction::List)
            && self
                .remaining
                .try_update(
                    std::sync::atomic::Ordering::SeqCst,
                    std::sync::atomic::Ordering::SeqCst,
                    |left| left.checked_sub(1),
                )
                .is_ok()
        {
            self.sessions
                .rename_session(
                    &self.owner,
                    RenameAiSessionInput {
                        session_id: self.session_id,
                        title: format!("Concurrent {}", Uuid::new_v4()),
                        client_mutation_id: Uuid::new_v4(),
                        expected_title_revision: None,
                    },
                )
                .await
                .expect("concurrent rename commits inbox event");
        }
        AiAccessDecision::allow("test", "test-v1")
    }
    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-v1")
    }
}

#[tokio::test]
async fn activity_snapshot_retries_changed_inbox_horizon_and_bounds_continuous_churn() {
    let sessions = Arc::new(service().await);
    let owner = principal("snapshot-owner");
    let session = sessions
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: None,
            },
        )
        .await
        .unwrap();
    let reader = |changes| {
        OrmAiSessionService::new(
            sessions.database().clone(),
            Arc::new(ChangeInboxDuringList {
                sessions: sessions.clone(),
                owner: owner.clone(),
                session_id: session.id,
                remaining: std::sync::atomic::AtomicUsize::new(changes),
            }),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
        )
    };
    let page = || {
        KeysetConnectionInput {
            first: Some(50),
            ..Default::default()
        }
        .validate(50, 200)
        .unwrap()
    };
    let snapshot = reader(1).sessions(&owner, page()).await.unwrap();
    assert_eq!(snapshot.activity_snapshot.inbox_watermark, 2);
    assert_eq!(snapshot.activity_snapshot.sessions.len(), 1);
    assert_eq!(
        snapshot.activity_snapshot.sessions[0].state,
        Some(AiSessionActivityState::Prompt)
    );
    assert!(matches!(
        reader(10).sessions(&owner, page()).await,
        Err(AiError::Conflict)
    ));
    let other = reader(0)
        .sessions(&principal("other-owner"), page())
        .await
        .unwrap();
    assert!(other.edges.is_empty());
    assert!(other.activity_snapshot.sessions.is_empty());
    assert_eq!(other.activity_snapshot.inbox_watermark, 0);
}

struct RevocableListPolicy(std::sync::atomic::AtomicBool);

#[async_trait]
impl AiAccessPolicy for RevocableListPolicy {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            AiAccessDecision::allow("test", "test-v1")
        } else {
            AiAccessDecision::deny("revoked", "test-v2")
        }
    }
    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("test", "test-v1")
    }
}

#[tokio::test]
async fn activity_snapshot_rechecks_current_scope_policy_without_cached_status() {
    let sessions = service().await;
    let owner = principal("revocable-owner");
    sessions
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: None,
            },
        )
        .await
        .unwrap();
    let policy = Arc::new(RevocableListPolicy(std::sync::atomic::AtomicBool::new(
        true,
    )));
    let reader = OrmAiSessionService::new(
        sessions.database().clone(),
        policy.clone(),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    );
    let page = || {
        KeysetConnectionInput {
            first: Some(50),
            ..Default::default()
        }
        .validate(50, 200)
        .unwrap()
    };
    assert_eq!(
        reader
            .sessions(&owner, page())
            .await
            .unwrap()
            .activity_snapshot
            .sessions
            .len(),
        1
    );
    policy.0.store(false, std::sync::atomic::Ordering::SeqCst);
    let denied = reader.sessions(&owner, page()).await.unwrap();
    assert!(denied.edges.is_empty());
    assert!(denied.activity_snapshot.sessions.is_empty());
}

#[tokio::test]
async fn run_session_lookup_rechecks_policy_and_preserves_archive_delete_visibility() {
    let sessions = service().await;
    let owner = principal("run-shell-owner");
    let session = sessions
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: None,
            },
        )
        .await
        .unwrap();
    let sent = sessions
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Inspect without effects".into(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .unwrap();
    let policy = Arc::new(RevocableListPolicy(std::sync::atomic::AtomicBool::new(
        true,
    )));
    let reader = OrmAiSessionService::new(
        sessions.database().clone(),
        policy.clone(),
        Arc::new(ProtectionPolicy),
        Arc::new(DatabaseManagedContentProtector),
    );
    let run = AiRunId(sent.run_id);
    assert_eq!(
        reader
            .session_for_run(&owner, run)
            .await
            .unwrap()
            .unwrap()
            .state,
        "active"
    );
    policy.0.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        reader.session_for_run(&owner, run).await,
        Err(AiError::Forbidden)
    ));
    policy.0.store(true, std::sync::atomic::Ordering::SeqCst);
    sessions
        .archive_session(&owner, AiSessionId(session.id))
        .await
        .unwrap();
    assert_eq!(
        reader
            .session_for_run(&owner, run)
            .await
            .unwrap()
            .unwrap()
            .state,
        "archived"
    );
    sessions
        .delete_session(&owner, AiSessionId(session.id))
        .await
        .unwrap();
    assert!(reader.session_for_run(&owner, run).await.unwrap().is_none());
}

/// Counts every host policy and content-protection call so a refusal can be
/// shown to happen before any read, decryption or write.
#[derive(Default)]
struct Calls {
    access: std::sync::atomic::AtomicUsize,
    protection: std::sync::atomic::AtomicUsize,
}

impl Calls {
    fn total(&self) -> usize {
        self.access.load(std::sync::atomic::Ordering::SeqCst)
            + self.protection.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn reset(&self) {
        self.access.store(0, std::sync::atomic::Ordering::SeqCst);
        self.protection
            .store(0, std::sync::atomic::Ordering::SeqCst);
    }

    fn access(&self) {
        self.access
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn protection(&self) {
        self.protection
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

struct CountingAccess(Arc<Calls>);

#[async_trait]
impl AiAccessPolicy for CountingAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        self.0.access();
        AiAccessDecision::allow("test", "test-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        self.0.access();
        AiAccessDecision::allow("test", "test-v1")
    }
}

struct CountingProtectionPolicy(Arc<Calls>);

#[async_trait]
impl AiContentProtectionPolicyResolver for CountingProtectionPolicy {
    async fn resolve(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        self.0.protection();
        ProtectionPolicy.resolve(principal, scope).await
    }
}

struct CountingProtector(Arc<Calls>);

#[async_trait]
impl AiContentProtector for CountingProtector {
    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<ProtectedContentEnvelope, ContentProtectionError> {
        self.0.protection();
        DatabaseManagedContentProtector
            .protect(policy, context, value)
            .await
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: &ContentProtectionContext,
        envelope: &ProtectedContentEnvelope,
    ) -> Result<serde_json::Value, ContentProtectionError> {
        self.0.protection();
        DatabaseManagedContentProtector
            .open(policy, context, envelope)
            .await
    }
}

/// Request credentials that must never act as the user they were derived from:
/// a session-bound delegation, a sessionless grant, and a credential with no
/// grant kind that still carries an actor and an exact operation binding.
fn refused_request_principals(owner: &AuthPrincipal) -> Vec<AuthPrincipal> {
    let AuthPrincipal::User(user) = owner.clone() else {
        unreachable!("session fixture owner is a user session")
    };
    let actor = || agql_auth::ActorIdentity {
        sub: "ai-coordinator".to_owned(),
        amr: vec!["service".to_owned()],
    };
    let operation =
        || agql_auth::ExactOperationBinding::new("RecordsCount", "sha256:reviewed-document");
    let mut delegated = user.clone();
    delegated.token_claims.grant_kind =
        Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
    delegated.token_claims.actor = Some(actor());
    delegated.token_claims.operation = Some(operation());
    let mut bare_delegated = user.clone();
    bare_delegated.token_claims.grant_kind =
        Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
    let mut sessionless = user.clone();
    sessionless.token_claims.grant_kind = Some(agql_auth::AccessTokenGrantKind::Sessionless);
    let mut narrowed = user;
    narrowed.token_claims.grant_kind = None;
    narrowed.token_claims.actor = Some(actor());
    narrowed.token_claims.operation = Some(operation());
    vec![
        AuthPrincipal::User(delegated),
        AuthPrincipal::User(bare_delegated),
        AuthPrincipal::User(sessionless),
        AuthPrincipal::User(narrowed),
    ]
}

fn last_twenty() -> graphql_orm::graphql::pagination::ValidatedKeysetConnection {
    KeysetConnectionInput {
        last: Some(20),
        ..Default::default()
    }
    .validate(20, 100)
    .expect("page should validate")
}

/// A delegated or sessionless credential used to submit a message would be
/// persisted as the run's principal reference. Workers resolve that reference
/// to the parent user session, so the run would act with the full user's
/// authority. Every session root refuses such a credential before any policy
/// call, decryption, read or write, whether or not run authorization is
/// configured.
#[tokio::test]
async fn delegated_request_principals_are_refused_on_every_session_root() {
    let calls = Arc::new(Calls::default());
    let base = service().await;
    let service = OrmAiSessionService::new(
        base.database().clone(),
        Arc::new(CountingAccess(calls.clone())),
        Arc::new(CountingProtectionPolicy(calls.clone())),
        Arc::new(CountingProtector(calls.clone())),
    );
    let runs = run_service(&service);
    let owner = principal("owner");
    let session = service
        .create_session(
            &owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some("Research".to_owned()),
            },
        )
        .await
        .expect("owner creates a session");
    let sent = service
        .send_message(
            &owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Find records containing the example term".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("the owner's own session credential submits");
    let head = service
        .session(&owner, AiSessionId(session.id))
        .await
        .expect("owner reads the session")
        .expect("session exists")
        .stream_head;

    for refused in refused_request_principals(&owner) {
        calls.reset();
        let id = AiSessionId(session.id);
        let refusals = [
            service
                .send_message(
                    &refused,
                    SendAiMessageInput {
                        session_id: session.id,
                        text: "Delete every record".to_owned(),
                        attachment_ids: vec![],
                        client_message_id: Uuid::new_v4(),
                        references: Vec::new(),
                    },
                )
                .await
                .err(),
            service
                .conversation_bootstrap(&refused, id, 20, 20, 20)
                .await
                .err(),
            service.sessions(&refused, last_twenty()).await.err(),
            service.session(&refused, id).await.err(),
            service
                .session_for_run(&refused, AiRunId(sent.run_id))
                .await
                .err(),
            service.session_stream_head(&refused, id).await.err(),
            service.messages(&refused, id, last_twenty()).await.err(),
            service
                .message_blocks(&refused, sent.message_id, None, 10)
                .await
                .err(),
            service.session_event_page(&refused, id, 0, 10).await.err(),
            service
                .create_session(
                    &refused,
                    CreateAiSessionInput {
                        execution_selection: None,
                        scope: scope_input(),
                        title: Some("Delegated".to_owned()),
                    },
                )
                .await
                .err(),
            service
                .pin_execution_selection(
                    &refused,
                    PinAiSessionExecutionSelectionInput {
                        session_id: session.id,
                        execution_selection: AiSessionExecutionSelectionInput {
                            provider: AiSessionProviderKind::OpenAi,
                            profile_id: "profile".to_owned(),
                            model: "model".to_owned(),
                            reasoning_effort: ModelReasoningEffort::Low,
                        },
                    },
                )
                .await
                .err(),
            service
                .rename_session(
                    &refused,
                    RenameAiSessionInput {
                        session_id: session.id,
                        title: "Renamed".to_owned(),
                        client_mutation_id: Uuid::new_v4(),
                        expected_title_revision: None,
                    },
                )
                .await
                .err(),
            service.archive_session(&refused, id).await.err(),
            service.restore_session(&refused, id).await.err(),
            service.delete_session(&refused, id).await.err(),
        ];
        for (root, refusal) in refusals.into_iter().enumerate() {
            assert!(
                matches!(refusal, Some(AiError::ReauthorizationFailed)),
                "root {root} must refuse a delegated credential: {refusal:?}"
            );
        }
        assert_eq!(
            calls.total(),
            0,
            "a refused credential must reach no host policy or content protection"
        );
    }

    // Nothing was persisted: one session, one message, one queued run, and the
    // durable stream head is unchanged.
    let current = service
        .session(&owner, AiSessionId(session.id))
        .await
        .expect("owner reads the session")
        .expect("session still exists");
    assert_eq!(current.stream_head, head);
    assert_eq!(current.state, "active");
    assert_eq!(current.title, "Research");
    assert_eq!(
        service
            .sessions(&owner, last_twenty())
            .await
            .expect("owner lists sessions")
            .edges
            .len(),
        1
    );
    let messages = service
        .messages(&owner, AiSessionId(session.id), last_twenty())
        .await
        .expect("owner reads messages");
    assert_eq!(messages.edges.len(), 1);
    assert_eq!(messages.edges[0].node.id, sent.message_id);
    let claimed = runs
        .claim_next("worker")
        .await
        .expect("claim succeeds")
        .expect("the owner's run is queued");
    assert_eq!(claimed.run_id().0, sent.run_id);
    assert_eq!(claimed.principal_reference(), &owner.reference());
    assert!(runs.claim_next("worker-2").await.unwrap().is_none());
}
