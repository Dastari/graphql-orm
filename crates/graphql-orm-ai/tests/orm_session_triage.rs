//! Durable per-principal session triage (settle/unsettle, pin, snooze),
//! lightweight visit/unread tracking, authorization denial, GraphQL wiring,
//! and 0.85.0 -> 0.88.0 backup/restore compatibility.

#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenGrantKind, AccessTokenMetadata, ApiTokenPrincipal, ApiTokenPrincipalKind,
    AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock, PrincipalReference,
    ResolvedPrincipal, SessionContext, SystemClock,
};
use async_graphql::{EmptySubscription, Request, Schema};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    ApplyOptions, GraphqlOrmBackupRuntime, OrmSchemaModule, RestoreContext, SchemaModuleCatalog,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

#[derive(Debug)]
struct MutableClock(Mutex<OffsetDateTime>);

impl MutableClock {
    fn new(now: OffsetDateTime) -> Self {
        Self(Mutex::new(now))
    }

    fn advance(&self, delta: Duration) {
        let mut guard = self.0.lock().expect("clock lock");
        *guard += delta;
    }
}

impl Clock for MutableClock {
    fn now(&self) -> OffsetDateTime {
        *self.0.lock().expect("clock lock")
    }
}

struct PolicyFlags {
    allow_read: AtomicBool,
    allow_write: AtomicBool,
    allow_list: AtomicBool,
    allow_session: AtomicBool,
}

impl PolicyFlags {
    fn allow_all() -> Self {
        Self {
            allow_read: AtomicBool::new(true),
            allow_write: AtomicBool::new(true),
            allow_list: AtomicBool::new(true),
            allow_session: AtomicBool::new(true),
        }
    }
}

struct ConfigurableAccess(Arc<PolicyFlags>);

#[async_trait]
impl AiAccessPolicy for ConfigurableAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        let allowed = match action {
            AiSessionAction::List => self.0.allow_list.load(Ordering::SeqCst),
            AiSessionAction::Read => self.0.allow_read.load(Ordering::SeqCst),
            AiSessionAction::Write
            | AiSessionAction::Create
            | AiSessionAction::Archive
            | AiSessionAction::Delete => self.0.allow_write.load(Ordering::SeqCst),
            AiSessionAction::Subscribe => self.0.allow_read.load(Ordering::SeqCst),
        };
        if allowed {
            AiAccessDecision::allow("triage-test-allow", "v1")
        } else {
            AiAccessDecision::deny("triage-test-scope-denied", "v1")
        }
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        if !self.0.allow_session.load(Ordering::SeqCst) {
            return AiAccessDecision::deny("triage-test-session-denied", "v1");
        }
        let allowed = match action {
            AiSessionAction::Read | AiSessionAction::List | AiSessionAction::Subscribe => {
                self.0.allow_read.load(Ordering::SeqCst)
            }
            AiSessionAction::Write
            | AiSessionAction::Create
            | AiSessionAction::Archive
            | AiSessionAction::Delete => self.0.allow_write.load(Ordering::SeqCst),
        };
        if allowed {
            AiAccessDecision::allow("triage-test-allow", "v1")
        } else {
            AiAccessDecision::deny("triage-test-action-denied", "v1")
        }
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

struct StaticPrincipalResolver {
    principal: AuthPrincipal,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl CurrentPrincipalResolver for StaticPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

fn user_principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: subject.to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec!["ai:chat".to_owned()],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("tenant-triage".to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
}

fn delegated_user_principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::User(AuthUser {
        user_id: subject.to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec!["ai:chat".to_owned()],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("tenant-triage".to_owned()),
            grant_kind: Some(AccessTokenGrantKind::SessionBoundDelegation),
            ..AccessTokenMetadata::default()
        },
    })
}

fn api_token_principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::ApiToken(ApiTokenPrincipal {
        token_id: Uuid::new_v4(),
        subject: subject.to_owned(),
        principal_kind: ApiTokenPrincipalKind::integration(),
        scopes: vec!["ai:chat".to_owned()],
        audience: None,
        resource_type: None,
        resource_id: None,
        expires_at: OffsetDateTime::now_utc() + Duration::hours(1),
    })
}

fn scope_input() -> AiScopeInput {
    AiScopeInput {
        kind: "workspace".to_owned(),
        id: "triage-workspace".to_owned(),
        tenant_id: Some("tenant-triage".to_owned()),
    }
}

struct Fixture {
    database: Database<SqliteBackend>,
    sessions: Arc<OrmAiSessionService>,
    triage: Arc<OrmAiSessionTriageService>,
    inbox: Arc<OrmAiInboxService>,
    runs: OrmAiRunService,
    cancellation: Arc<OrmAiRunCancellationService>,
    clock: Arc<MutableClock>,
    policy_flags: Arc<PolicyFlags>,
    alice: AuthPrincipal,
    bob: AuthPrincipal,
}

async fn fixture() -> Fixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-session-triage-test-v1",
            "AI session triage test",
            module.entities(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply");
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(SystemClock))
        .readiness_proof()
        .await
        .expect("test store should record live epoch");

    let start = OffsetDateTime::now_utc();
    let clock = Arc::new(MutableClock::new(start));
    let policy_flags = Arc::new(PolicyFlags::allow_all());
    let access: Arc<dyn AiAccessPolicy> = Arc::new(ConfigurableAccess(policy_flags.clone()));
    let protection_policy: Arc<dyn AiContentProtectionPolicyResolver> = Arc::new(ProtectionPolicy);
    let protector: Arc<dyn AiContentProtector> = Arc::new(DatabaseManagedContentProtector);

    let alice = user_principal("alice");
    let bob = user_principal("bob");

    let sessions = Arc::new(OrmAiSessionService::new(
        database.clone(),
        access.clone(),
        protection_policy.clone(),
        protector.clone(),
    ));
    let triage = Arc::new(OrmAiSessionTriageService::new(
        database.clone(),
        access.clone(),
        clock.clone(),
    ));
    let principal_resolver: Arc<dyn CurrentPrincipalResolver> = Arc::new(StaticPrincipalResolver {
        principal: alice.clone(),
        clock: clock.clone(),
    });
    let inbox = Arc::new(OrmAiInboxService::new(
        database.clone(),
        principal_resolver.clone(),
        access.clone(),
        protection_policy.clone(),
        protector.clone(),
    ));
    let hub = Arc::new(AiRunCancellationHub::new(32).expect("hub limits should validate"));
    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(1), Duration::minutes(1), 16, 3, 3)
            .expect("run limits should validate"),
    )
    .with_cancellation_hub(hub.clone());
    let cancellation = Arc::new(OrmAiRunCancellationService::new(
        database.clone(),
        access,
        protection_policy,
        protector,
        principal_resolver,
        clock.clone(),
        AiRunCancellationLimits::default(),
        hub,
    ));

    Fixture {
        database,
        sessions,
        triage,
        inbox,
        runs,
        cancellation,
        clock,
        policy_flags,
        alice,
        bob,
    }
}

async fn create_session(
    sessions: &OrmAiSessionService,
    principal: &AuthPrincipal,
    title: &str,
) -> AiSessionView {
    sessions
        .create_session(
            principal,
            CreateAiSessionInput {
                execution_selection: None,
                scope: scope_input(),
                title: Some(title.to_owned()),
            },
        )
        .await
        .expect("session should be created")
}

async fn send_message(
    sessions: &OrmAiSessionService,
    principal: &AuthPrincipal,
    session_id: Uuid,
    text: &str,
) -> SendAiMessagePayload {
    sessions
        .send_message(
            principal,
            SendAiMessageInput {
                session_id,
                text: text.to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: vec![],
            },
        )
        .await
        .expect("message should send")
}

#[tokio::test]
async fn settle_during_active_run_applies_at_clean_turn_end_and_unsettles_on_failure_or_new_input()
{
    let fx = fixture().await;
    let session = create_session(&fx.sessions, &fx.alice, "Active run triage").await;

    // Idle settle applies immediately without archiving the session.
    let settled = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .expect("idle session should settle");
    assert!(settled.settled);
    assert!(settled.settled_at.is_some());
    assert_eq!(
        settled.settled_override,
        Some(AiSessionSettledOverride::Settled)
    );
    assert_eq!(settled.unsettled_at, None);
    let shell = fx
        .sessions
        .session(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(shell.state, "active");
    assert_eq!(shell.archived_at, None);

    // Sending a new user message automatically unsettles the session back to active.
    let _sent_1 = send_message(&fx.sessions, &fx.alice, session.id, "First prompt").await;
    let after_msg = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!after_msg.settled);
    assert_eq!(after_msg.settled_at, None);
    assert_eq!(
        after_msg.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after_msg.unsettled_at.is_some());

    // Settling while a run is queued/running defers cleanly to PendingTurnEnd.
    let lease = fx
        .runs
        .claim_next("worker-1")
        .await
        .unwrap()
        .expect("run should claim");
    let running = fx.runs.start(&lease).await.unwrap();
    let pending = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .expect("settle during active run should record pending_turn_end");
    assert!(!pending.settled);
    assert_eq!(pending.settled_at, None);
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Completing the run cleanly applies the deferred settle!
    fx.runs
        .finish(
            &running,
            AiRunCompletion::new(AiRunState::Completed, "ok", None, None).unwrap(),
        )
        .await
        .expect("run should complete");
    let auto_settled = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(auto_settled.settled);
    assert!(auto_settled.settled_at.is_some());
    assert_eq!(
        auto_settled.settled_override,
        Some(AiSessionSettledOverride::Settled)
    );

    // A second run that fails automatically leaves/unsettles the session.
    let _sent_2 = send_message(&fx.sessions, &fx.alice, session.id, "Second prompt").await;
    let lease_2 = fx
        .runs
        .claim_next("worker-1")
        .await
        .unwrap()
        .expect("second run should claim");
    let running_2 = fx.runs.start(&lease_2).await.unwrap();
    let pending_2 = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        pending_2.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );
    fx.runs
        .finish(
            &running_2,
            AiRunCompletion::new(
                AiRunState::Failed,
                "boom",
                Some("provider_error".to_owned()),
                None,
            )
            .unwrap(),
        )
        .await
        .expect("run should fail");
    let after_fail = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!after_fail.settled);
    assert_eq!(after_fail.settled_at, None);
    assert_eq!(
        after_fail.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after_fail.unsettled_at.is_some());

    // A cancelled run also clears pending settle and unsettles.
    let sent_3 = send_message(&fx.sessions, &fx.alice, session.id, "Third prompt").await;
    let pending_3 = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        pending_3.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );
    fx.cancellation
        .request_cancellation(
            &fx.alice,
            CancelAiRunInput {
                session_id: session.id,
                run_id: sent_3.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("cancellation should succeed");
    let after_cancel = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!after_cancel.settled);
    assert_eq!(
        after_cancel.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after_cancel.unsettled_at.is_some());
}

#[tokio::test]
async fn pending_approval_prevents_settle_and_unsettles_pending_turn_end() {
    let fx = fixture().await;
    let session = create_session(&fx.sessions, &fx.alice, "Approval triage").await;
    let sent = send_message(&fx.sessions, &fx.alice, session.id, "Needs approval").await;

    let lease = fx.runs.claim_next("worker-1").await.unwrap().unwrap();
    let running = fx.runs.start(&lease).await.unwrap();
    let pending = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Move the run into waiting_approval (simulating approval pause) via ORM update
    // and verify settle refuses while waiting_approval is active.
    graphql_orm::sqlx::query(
        "UPDATE graphql_orm_ai_runs SET state = 'waiting_approval' WHERE id = ?",
    )
    .bind(sent.run_id.to_string())
    .execute(fx.database.pool())
    .await
    .expect("run state update");

    let refused = fx
        .triage
        .settle_session(
            &fx.alice,
            SettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .expect_err("pending approval must refuse settle");
    assert!(matches!(refused, AiError::Conflict));

    // Also verify manual unsettle works cleanly on a waiting_approval session.
    let unsettled = fx
        .triage
        .unsettle_session(
            &fx.alice,
            UnsettleAiSessionInput {
                session_id: session.id,
            },
        )
        .await
        .unwrap();
    assert!(!unsettled.settled);
    assert_eq!(
        unsettled.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    drop(running);
}

#[tokio::test]
async fn pin_ordering_and_snooze_wakeup_with_inbox_events() {
    let fx = fixture().await;
    let s1 = create_session(&fx.sessions, &fx.alice, "Session 1").await;
    let s2 = create_session(&fx.sessions, &fx.alice, "Session 2").await;
    let s3 = create_session(&fx.sessions, &fx.alice, "Session 3").await;

    // Pin s3 with order key "a" and s1 with order key "b"; s2 remains unpinned.
    let p3 = fx
        .triage
        .pin_session(
            &fx.alice,
            PinAiSessionInput {
                session_id: s3.id,
                pin_order_key: Some("a-first".to_owned()),
            },
        )
        .await
        .unwrap();
    assert!(p3.pinned);
    assert_eq!(p3.pin_order_key.as_deref(), Some("a-first"));
    let p1 = fx
        .triage
        .pin_session(
            &fx.alice,
            PinAiSessionInput {
                session_id: s1.id,
                pin_order_key: Some("b-second".to_owned()),
            },
        )
        .await
        .unwrap();
    assert!(p1.pinned);

    let ordered = fx
        .triage
        .list_triage_sessions(&fx.alice, AiSessionTriageFilterInput::default(), 50)
        .await
        .unwrap();
    assert_eq!(
        ordered
            .iter()
            .map(|entry| entry.session.id)
            .collect::<Vec<_>>(),
        vec![s3.id, s1.id, s2.id]
    );

    // Filter pinned only.
    let pinned_only = fx
        .triage
        .list_triage_sessions(
            &fx.alice,
            AiSessionTriageFilterInput {
                pinned: Some(true),
                ..Default::default()
            },
            50,
        )
        .await
        .unwrap();
    assert_eq!(
        pinned_only
            .iter()
            .map(|entry| entry.session.id)
            .collect::<Vec<_>>(),
        vec![s3.id, s1.id]
    );

    // Unpinning s3 moves it back behind s1.
    let unpinned = fx
        .triage
        .unpin_session(&fx.alice, UnpinAiSessionInput { session_id: s3.id })
        .await
        .unwrap();
    assert!(!unpinned.pinned);
    assert_eq!(unpinned.pinned_at, None);
    assert_eq!(unpinned.pin_order_key, None);

    // Snooze validation rejects past/present timestamps.
    let now = fx.clock.now().unix_timestamp();
    let bad_snooze = fx
        .triage
        .snooze_session(
            &fx.alice,
            SnoozeAiSessionInput {
                session_id: s2.id,
                snoozed_until: now,
            },
        )
        .await
        .expect_err("non-future snooze must fail");
    assert!(matches!(bad_snooze, AiError::InvalidInput(_)));

    // Snooze s2 for 60 seconds and s3 for 300 seconds.
    let s2_until = now + 60;
    let s3_until = now + 300;
    let snoozed_2 = fx
        .triage
        .snooze_session(
            &fx.alice,
            SnoozeAiSessionInput {
                session_id: s2.id,
                snoozed_until: s2_until,
            },
        )
        .await
        .unwrap();
    assert!(snoozed_2.snoozed);
    assert_eq!(snoozed_2.snoozed_until, Some(s2_until));

    fx.triage
        .snooze_session(
            &fx.alice,
            SnoozeAiSessionInput {
                session_id: s3.id,
                snoozed_until: s3_until,
            },
        )
        .await
        .unwrap();

    // Active (non-snoozed) filter excludes both s2 and s3.
    let active_not_snoozed = fx
        .triage
        .list_triage_sessions(
            &fx.alice,
            AiSessionTriageFilterInput {
                snoozed: Some(false),
                ..Default::default()
            },
            50,
        )
        .await
        .unwrap();
    assert_eq!(
        active_not_snoozed
            .iter()
            .map(|entry| entry.session.id)
            .collect::<Vec<_>>(),
        vec![s1.id]
    );

    // Advance clock past s2's snooze window and run the snooze wakeup sweep.
    fx.clock.advance(Duration::seconds(65));
    let before_inbox = fx.inbox.inbox_event_page(&fx.alice, 0, 100).await.unwrap();
    let report = fx.triage.wake_expired_snoozes().await.unwrap();
    assert_eq!(report.candidates_scanned, 1);
    assert_eq!(report.sessions_woken, 1);
    assert_eq!(report.sessions_cleared_inactive, 0);
    assert_eq!(report.sessions_conflicted, 0);

    // Inbox received a durable `session_snooze_woke` event!
    let after_inbox = fx
        .inbox
        .inbox_event_page(&fx.alice, before_inbox.watermark, 100)
        .await
        .unwrap();
    assert_eq!(after_inbox.events.len(), 1);
    assert_eq!(after_inbox.events[0].session_id, s2.id);
    assert_eq!(after_inbox.events[0].event_type, "session_snooze_woke");
    assert_eq!(
        after_inbox.events[0].payload.0,
        json!({
            "format": "session_triage_event_v1",
            "action": "snooze_woke",
            "reason": "snooze_elapsed"
        })
    );

    let s2_triage = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(s2.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!s2_triage.snoozed);
    assert_eq!(s2_triage.snoozed_until, None);
    assert_eq!(s2_triage.last_snooze_wake_at, Some(now + 65));

    // New user input on snoozed s3 wakes it immediately with an inbox event!
    let _ = send_message(&fx.sessions, &fx.alice, s3.id, "Wake up early").await;
    let s3_triage = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(s3.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!s3_triage.snoozed);
    assert_eq!(s3_triage.snoozed_until, None);
    assert!(s3_triage.last_snooze_wake_at.is_some());

    let wake_events = fx
        .inbox
        .inbox_event_page(&fx.alice, after_inbox.watermark, 100)
        .await
        .unwrap();
    assert!(wake_events.events.iter().any(|event| {
        event.session_id == s3.id
            && event.event_type == "session_snooze_woke"
            && event.payload.0["reason"] == "user_input"
    }));
}

#[tokio::test]
async fn lightweight_visit_and_unread_tracking_never_mutates_session_timestamps_or_events() {
    let fx = fixture().await;
    let session = create_session(&fx.sessions, &fx.alice, "Visit tracking").await;

    // Empty newly created session is not unread.
    let initial = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(!initial.unread);
    assert_eq!(initial.last_visited_at, None);

    // Sending a message makes it unread.
    let _ = send_message(&fx.sessions, &fx.alice, session.id, "Hello").await;
    let before_visit_shell = fx
        .sessions
        .session(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    let before_events = fx
        .sessions
        .session_event_page(&fx.alice, AiSessionId(session.id), 0, 100)
        .await
        .unwrap();
    let before_inbox = fx.inbox.inbox_event_page(&fx.alice, 0, 100).await.unwrap();

    let unread_state = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(unread_state.unread);

    // Advance clock so any unintended timestamp bump on AiSessionRecord would be obvious.
    fx.clock.advance(Duration::seconds(120));
    let visited = fx
        .triage
        .mark_session_visited(
            &fx.alice,
            MarkAiSessionVisitedInput {
                session_id: session.id,
                visited_at: None,
            },
        )
        .await
        .unwrap();
    assert!(!visited.unread);
    assert!(visited.last_visited_at.is_some());
    assert_eq!(visited.marked_unread_at, None);

    // Verify AiSessionRecord, session event stream, and inbox stream are UNCHANGED!
    let after_visit_shell = fx
        .sessions
        .session(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    let after_events = fx
        .sessions
        .session_event_page(&fx.alice, AiSessionId(session.id), 0, 100)
        .await
        .unwrap();
    let after_inbox = fx.inbox.inbox_event_page(&fx.alice, 0, 100).await.unwrap();
    assert_eq!(
        after_visit_shell.last_activity_at,
        before_visit_shell.last_activity_at
    );
    assert_eq!(
        after_visit_shell.stream_head,
        before_visit_shell.stream_head
    );
    assert_eq!(after_events.watermark, before_events.watermark);
    assert_eq!(after_events.events.len(), before_events.events.len());
    assert_eq!(after_inbox.watermark, before_inbox.watermark);

    // Explicitly marking unread flips unread=true without bumping session timestamps/events.
    let marked_unread = fx
        .triage
        .mark_session_unread(
            &fx.alice,
            MarkAiSessionUnreadInput {
                session_id: session.id,
            },
        )
        .await
        .unwrap();
    assert!(marked_unread.unread);
    assert_eq!(marked_unread.last_visited_at, visited.last_visited_at);
    assert!(marked_unread.marked_unread_at.is_some());

    let after_unread_shell = fx
        .sessions
        .session(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        after_unread_shell.last_activity_at,
        before_visit_shell.last_activity_at
    );
    assert_eq!(
        after_unread_shell.stream_head,
        before_visit_shell.stream_head
    );

    // Visiting again clears marked_unread_at, and new activity even in the same
    // second flips unread back to true via stream_head observation.
    let revisited = fx
        .triage
        .mark_session_visited(
            &fx.alice,
            MarkAiSessionVisitedInput {
                session_id: session.id,
                visited_at: None,
            },
        )
        .await
        .unwrap();
    assert!(!revisited.unread);
    let _ = send_message(&fx.sessions, &fx.alice, session.id, "Follow-up").await;
    let after_follow_up = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(after_follow_up.unread);
}

#[tokio::test]
async fn authorization_denial_and_cross_principal_isolation() {
    let fx = fixture().await;
    let alice_session = create_session(&fx.sessions, &fx.alice, "Alice private").await;
    let bob_session = create_session(&fx.sessions, &fx.bob, "Bob private").await;

    fx.triage
        .pin_session(
            &fx.alice,
            PinAiSessionInput {
                session_id: alice_session.id,
                pin_order_key: Some("a".to_owned()),
            },
        )
        .await
        .unwrap();
    fx.triage
        .mark_session_visited(
            &fx.alice,
            MarkAiSessionVisitedInput {
                session_id: alice_session.id,
                visited_at: None,
            },
        )
        .await
        .unwrap();

    // 1. Cross-user isolation: Bob cannot read or mutate Alice's triage/visit state
    // even though the host policy allows Bob in the same scope.
    assert_eq!(
        fx.triage
            .session_triage(&fx.bob, AiSessionId(alice_session.id))
            .await
            .unwrap(),
        None
    );
    let bob_batch = fx
        .triage
        .sessions_triage(
            &fx.bob,
            vec![AiSessionId(alice_session.id), AiSessionId(bob_session.id)],
        )
        .await
        .unwrap();
    assert_eq!(bob_batch.len(), 1);
    assert_eq!(bob_batch[0].session_id, bob_session.id);

    let bob_list = fx
        .triage
        .list_triage_sessions(&fx.bob, AiSessionTriageFilterInput::default(), 50)
        .await
        .unwrap();
    assert_eq!(bob_list.len(), 1);
    assert_eq!(bob_list[0].session.id, bob_session.id);

    assert!(matches!(
        fx.triage
            .settle_session(
                &fx.bob,
                SettleAiSessionInput {
                    session_id: alice_session.id
                }
            )
            .await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        fx.triage
            .pin_session(
                &fx.bob,
                PinAiSessionInput {
                    session_id: alice_session.id,
                    pin_order_key: None
                }
            )
            .await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        fx.triage
            .snooze_session(
                &fx.bob,
                SnoozeAiSessionInput {
                    session_id: alice_session.id,
                    snoozed_until: fx.clock.now().unix_timestamp() + 300
                }
            )
            .await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        fx.triage
            .mark_session_visited(
                &fx.bob,
                MarkAiSessionVisitedInput {
                    session_id: alice_session.id,
                    visited_at: None
                }
            )
            .await,
        Err(AiError::NotFound)
    ));
    assert!(matches!(
        fx.triage
            .mark_session_unread(
                &fx.bob,
                MarkAiSessionUnreadInput {
                    session_id: alice_session.id
                }
            )
            .await,
        Err(AiError::NotFound)
    ));

    // 2. Cross-principal-kind isolation: API token with same subject "alice"
    // cannot access User("alice")'s session or triage state.
    let alice_token = api_token_principal("alice");
    assert_eq!(
        fx.triage
            .session_triage(&alice_token, AiSessionId(alice_session.id))
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        fx.triage
            .unsettle_session(
                &alice_token,
                UnsettleAiSessionInput {
                    session_id: alice_session.id
                }
            )
            .await,
        Err(AiError::NotFound)
    ));

    // 3. Delegated credential is refused BEFORE any read/write.
    let delegated = delegated_user_principal("alice");
    assert!(matches!(
        fx.triage
            .session_triage(&delegated, AiSessionId(alice_session.id))
            .await,
        Err(AiError::ReauthorizationFailed)
    ));
    assert!(matches!(
        fx.triage
            .settle_session(
                &delegated,
                SettleAiSessionInput {
                    session_id: alice_session.id
                }
            )
            .await,
        Err(AiError::ReauthorizationFailed)
    ));

    // 4. Host AiAccessPolicy denial returns Forbidden.
    fx.policy_flags.allow_write.store(false, Ordering::SeqCst);
    assert!(matches!(
        fx.triage
            .settle_session(
                &fx.alice,
                SettleAiSessionInput {
                    session_id: alice_session.id
                }
            )
            .await,
        Err(AiError::Forbidden)
    ));
    // Read-only visit tracking still works when Read is allowed, then fails when Read is denied.
    assert!(
        fx.triage
            .mark_session_unread(
                &fx.alice,
                MarkAiSessionUnreadInput {
                    session_id: alice_session.id
                }
            )
            .await
            .is_ok()
    );
    fx.policy_flags.allow_read.store(false, Ordering::SeqCst);
    assert!(matches!(
        fx.triage
            .session_triage(&fx.alice, AiSessionId(alice_session.id))
            .await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        fx.triage
            .mark_session_visited(
                &fx.alice,
                MarkAiSessionVisitedInput {
                    session_id: alice_session.id,
                    visited_at: None
                }
            )
            .await,
        Err(AiError::Forbidden)
    ));
    fx.policy_flags.allow_list.store(false, Ordering::SeqCst);
    assert!(
        fx.triage
            .list_triage_sessions(&fx.alice, AiSessionTriageFilterInput::default(), 50)
            .await
            .unwrap()
            .is_empty()
    );

    // Restore flags and confirm Alice's state was never corrupted by denied calls.
    fx.policy_flags.allow_read.store(true, Ordering::SeqCst);
    let intact = fx
        .triage
        .session_triage(&fx.alice, AiSessionId(alice_session.id))
        .await
        .unwrap()
        .unwrap();
    assert!(intact.pinned);
    assert_eq!(intact.pin_order_key.as_deref(), Some("a"));
    assert!(intact.unread);
}

#[tokio::test]
async fn graphql_triage_roots_execute_end_to_end_and_enforce_auth() {
    let fx = fixture().await;
    let schema = Schema::build(AiQueryRoot, AiMutationRoot, EmptySubscription)
        .data(fx.sessions.clone() as Arc<dyn AiSessionService>)
        .data(fx.triage.clone() as Arc<dyn AiSessionTriageService>)
        .finish();
    let session = create_session(&fx.sessions, &fx.alice, "GraphQL triage").await;

    // Unauthenticated request fails closed.
    let unauth = schema
        .execute(Request::new(format!(
            "{{ aiSessionTriage(sessionId: \"{}\") {{ settled pinned }} }}",
            session.id
        )))
        .await;
    assert!(!unauth.errors.is_empty());

    // Pin + settle + mark visited via GraphQL as Alice.
    let pin_resp = schema
        .execute(
            Request::new(format!(
                "mutation {{ pinAiSession(input: {{ sessionId: \"{}\", pinOrderKey: \"01\" }}) {{ sessionId pinned pinOrderKey }} }}",
                session.id
            ))
            .data(fx.alice.clone()),
        )
        .await;
    assert!(pin_resp.errors.is_empty(), "{:?}", pin_resp.errors);
    assert_eq!(
        pin_resp.data.into_json().unwrap(),
        json!({
            "pinAiSession": {
                "sessionId": session.id,
                "pinned": true,
                "pinOrderKey": "01"
            }
        })
    );

    let list_resp = schema
        .execute(
            Request::new(
                "{ aiTriageSessions(filter: { pinned: true }, limit: 10) { session { id title } triage { pinned pinOrderKey unread } } }",
            )
            .data(fx.alice.clone()),
        )
        .await;
    assert!(list_resp.errors.is_empty(), "{:?}", list_resp.errors);
    assert_eq!(
        list_resp.data.into_json().unwrap(),
        json!({
            "aiTriageSessions": [{
                "session": { "id": session.id, "title": "GraphQL triage" },
                "triage": { "pinned": true, "pinOrderKey": "01", "unread": false }
            }]
        })
    );

    // Cross-user GraphQL mutation as Bob fails with NotFound.
    let bob_resp = schema
        .execute(
            Request::new(format!(
                "mutation {{ settleAiSession(input: {{ sessionId: \"{}\" }}) {{ settled }} }}",
                session.id
            ))
            .data(fx.bob.clone()),
        )
        .await;
    assert!(!bob_resp.errors.is_empty());
}

#[tokio::test]
async fn backup_085_upgrades_and_restores_cleanly_and_088_backup_preserves_triage_state() {
    let module = AiSchemaModule;
    let pre_088_entities = module
        .entities()
        .iter()
        .copied()
        .filter(|entity| {
            entity.table_name != "graphql_orm_ai_session_triage"
                && entity.table_name != "graphql_orm_ai_session_visits"
        })
        .collect::<Vec<_>>();
    assert_eq!(pre_088_entities.len(), 50);

    // 1. Seed a simulated 0.85.0 (current main) database and export a portable backup.
    let old_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("old SQLite should open");
    let old_plan = old_db
        .schema()
        .plan_migration_to_entities("ai-085", "AI 0.85.0", &pre_088_entities)
        .await
        .expect("0.85.0 plan");
    old_db
        .schema()
        .apply_migration(&old_plan, ApplyOptions::default())
        .await
        .expect("0.85.0 apply");

    let access: Arc<dyn AiAccessPolicy> =
        Arc::new(ConfigurableAccess(Arc::new(PolicyFlags::allow_all())));
    let protection_policy: Arc<dyn AiContentProtectionPolicyResolver> = Arc::new(ProtectionPolicy);
    let protector: Arc<dyn AiContentProtector> = Arc::new(DatabaseManagedContentProtector);
    let alice = user_principal("alice-restore");
    let old_sessions = OrmAiSessionService::new(
        old_db.clone(),
        access.clone(),
        protection_policy.clone(),
        protector.clone(),
    );
    let seeded = create_session(&old_sessions, &alice, "0.85.0 session").await;

    let old_snapshot_schema = old_db.schema_snapshot("ai-085", &pre_088_entities);
    let mut snap = old_db.begin_consistent_snapshot().await.unwrap();
    let mut old_rows = BTreeMap::new();
    for descriptor in old_db.list_backup_entities(&pre_088_entities) {
        let rows = old_db
            .export_table_rows(&mut snap, &descriptor)
            .await
            .unwrap();
        old_rows.insert(descriptor.table_name, rows);
    }
    drop(snap);

    // 2. Restore the old 50-table 0.85.0 backup into a fresh 0.85.0 DB, then upgrade
    // to 0.88.0 and verify strictly additive DDL and clean restore collection.
    let upgraded_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let dest_old_plan = upgraded_db
        .schema()
        .plan_migration_to_entities("ai-085", "AI 0.85.0", &pre_088_entities)
        .await
        .unwrap();
    upgraded_db
        .schema()
        .apply_migration(&dest_old_plan, ApplyOptions::default())
        .await
        .unwrap();
    let dest_old_schema = upgraded_db.schema_snapshot("ai-085", &pre_088_entities);
    upgraded_db
        .restore_backup_rows(
            &old_snapshot_schema,
            &dest_old_schema,
            &old_rows,
            &RestoreContext::empty_database(),
        )
        .await
        .expect("0.85.0 backup should restore into 0.85.0 schema");

    let upgrade_plan = upgraded_db
        .schema()
        .plan_migration_to_entities("ai-088", "AI 0.88.0 triage tables", module.entities())
        .await
        .expect("upgrade to 0.88.0 should plan");
    assert!(
        upgrade_plan
            .statements
            .iter()
            .all(|stmt| !stmt.contains("ALTER TABLE graphql_orm_ai_sessions")),
        "existing sessions table must remain untouched: {:?}",
        upgrade_plan.statements
    );
    upgraded_db
        .schema()
        .apply_migration(&upgrade_plan, ApplyOptions::default())
        .await
        .expect("additive 0.88.0 upgrade should apply");
    let replan = upgraded_db
        .schema()
        .plan_migration_to_entities("ai-088-replan", "replan", module.entities())
        .await
        .unwrap();
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);

    // Restore fact collection works on the upgraded restored database.
    let catalog = SchemaModuleCatalog::compose(&[&module]).unwrap();
    let fingerprint = catalog.modules()[0].fingerprint.clone();
    let facts = OrmAiRestoreFactCollector::new(upgraded_db.clone())
        .collect(&fingerprint)
        .await
        .expect("restore fact collector should succeed after 0.88.0 upgrade");
    assert_eq!(facts.run_count(), 0);

    // Also verify the 50 old 0.85.0 table backups import directly into a fresh 0.88.0 DB
    // because no existing table's column descriptors changed!
    let direct_088_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let full_088_plan = direct_088_db
        .schema()
        .plan_migration_to_entities("ai-088", "AI 0.88.0", module.entities())
        .await
        .unwrap();
    direct_088_db
        .schema()
        .apply_migration(&full_088_plan, ApplyOptions::default())
        .await
        .unwrap();
    for descriptor in direct_088_db.list_backup_entities(&pre_088_entities) {
        let rows = old_rows
            .get(&descriptor.table_name)
            .cloned()
            .unwrap_or_default();
        direct_088_db
            .import_table_rows(&descriptor, &rows, &RestoreContext::empty_database())
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "old 0.85.0 backup table {} should import into 0.88.0 schema: {err}",
                    descriptor.table_name
                )
            });
    }

    // Old restored session has default triage state and accepts new triage mutations.
    let clock = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let upgraded_triage =
        OrmAiSessionTriageService::new(upgraded_db.clone(), access.clone(), clock.clone());
    let default_view = upgraded_triage
        .session_triage(&alice, AiSessionId(seeded.id))
        .await
        .unwrap()
        .expect("restored session should be visible");
    assert!(!default_view.settled);
    assert!(!default_view.pinned);
    assert!(!default_view.snoozed);
    assert!(!default_view.unread);

    let snooze_until = clock.now().unix_timestamp() + 600;
    upgraded_triage
        .pin_session(
            &alice,
            PinAiSessionInput {
                session_id: seeded.id,
                pin_order_key: Some("k1".to_owned()),
            },
        )
        .await
        .unwrap();
    upgraded_triage
        .snooze_session(
            &alice,
            SnoozeAiSessionInput {
                session_id: seeded.id,
                snoozed_until: snooze_until,
            },
        )
        .await
        .unwrap();
    upgraded_triage
        .settle_session(
            &alice,
            SettleAiSessionInput {
                session_id: seeded.id,
            },
        )
        .await
        .unwrap();
    upgraded_triage
        .mark_session_unread(
            &alice,
            MarkAiSessionUnreadInput {
                session_id: seeded.id,
            },
        )
        .await
        .unwrap();

    // 3. Full 0.88.0 portable backup & restore roundtrip preserves all triage + visit state.
    let new_snapshot_schema = upgraded_db.schema_snapshot("ai-088", module.entities());
    let mut new_snap = upgraded_db.begin_consistent_snapshot().await.unwrap();
    let mut new_rows = BTreeMap::new();
    for descriptor in upgraded_db.list_backup_entities(module.entities()) {
        let rows = upgraded_db
            .export_table_rows(&mut new_snap, &descriptor)
            .await
            .unwrap();
        new_rows.insert(descriptor.table_name, rows);
    }
    drop(new_snap);

    let restored_088_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let restored_plan = restored_088_db
        .schema()
        .plan_migration_to_entities("ai-088", "AI 0.88.0", module.entities())
        .await
        .unwrap();
    restored_088_db
        .schema()
        .apply_migration(&restored_plan, ApplyOptions::default())
        .await
        .unwrap();
    let restored_schema = restored_088_db.schema_snapshot("ai-088", module.entities());
    restored_088_db
        .restore_backup_rows(
            &new_snapshot_schema,
            &restored_schema,
            &new_rows,
            &RestoreContext::empty_database(),
        )
        .await
        .expect("0.88.0 backup should restore cleanly");

    let restored_triage = OrmAiSessionTriageService::new(restored_088_db, access, clock);
    let roundtripped = restored_triage
        .session_triage(&alice, AiSessionId(seeded.id))
        .await
        .unwrap()
        .expect("roundtripped session triage should load");
    assert!(roundtripped.settled);
    assert_eq!(
        roundtripped.settled_override,
        Some(AiSessionSettledOverride::Settled)
    );
    assert!(roundtripped.pinned);
    assert_eq!(roundtripped.pin_order_key.as_deref(), Some("k1"));
    assert!(roundtripped.snoozed);
    assert_eq!(roundtripped.snoozed_until, Some(snooze_until));
    assert!(roundtripped.unread);
    assert!(roundtripped.marked_unread_at.is_some());
}
