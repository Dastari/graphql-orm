//! Owner-authorized retry and acknowledgement of failed runs.

#![cfg(feature = "sqlite")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use time::{Duration, OffsetDateTime};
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
        AiAccessDecision::allow("run-disposition-test", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("run-disposition-test", "v1")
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

struct StaticResolver {
    principal: AuthPrincipal,
    active: Arc<AtomicBool>,
    clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for StaticResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if !self.active.load(Ordering::SeqCst) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-disposition".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

struct Fixture {
    sessions: Arc<OrmAiSessionService>,
    runs: OrmAiRunService,
    dispositions: OrmAiRunDispositionService,
    owner: AuthPrincipal,
    active: Arc<AtomicBool>,
    clock: Arc<FixedClock>,
    extended: bool,
}

async fn fixture_on(database: Database<SqliteBackend>, migrate: bool) -> Fixture {
    fixture_on_with_authorization(database, migrate, false).await
}

struct RunIssuer {
    clock: Arc<FixedClock>,
    active: Arc<AtomicBool>,
}
#[async_trait]
impl AiRunAuthorizationIssuer for RunIssuer {
    async fn issue(
        &self,
        principal: &AuthPrincipal,
        _: Uuid,
        _: Uuid,
    ) -> Result<PrincipalReference, AiError> {
        if !self.active.load(Ordering::SeqCst) {
            return Err(AiError::ReauthorizationFailed);
        }
        let mut reference = principal.reference();
        reference.expires_at = Some(self.clock.now() + Duration::minutes(75));
        Ok(reference)
    }
}

async fn fixture_on_with_authorization(
    database: Database<SqliteBackend>,
    migrate: bool,
    extended: bool,
) -> Fixture {
    if migrate {
        let module = AiSchemaModule;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-run-disposition-test-v1",
                "AI run disposition test",
                module.entities(),
            )
            .await
            .expect("AI schema migration should plan");
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .expect("AI schema migration should apply");
        graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
            database.clone(),
            std::sync::Arc::new(agql_auth::SystemClock),
        )
        .readiness_proof()
        .await
        .expect("a test store should record its first live epoch");
    }
    let mut owner = principal("disposition-owner");
    if extended {
        let AuthPrincipal::User(user) = &mut owner else {
            unreachable!()
        };
        user.token_claims.expires_at = Some(OffsetDateTime::now_utc() + Duration::minutes(5));
    }
    let clock = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let active = Arc::new(AtomicBool::new(true));
    let access_policy: Arc<dyn AiAccessPolicy> = Arc::new(AllowAll);
    let protection_policy: Arc<dyn AiContentProtectionPolicyResolver> = Arc::new(ProtectionPolicy);
    let content_protector: Arc<dyn AiContentProtector> = Arc::new(DatabaseManagedContentProtector);
    let mut authoritative = owner.clone();
    if extended {
        let AuthPrincipal::User(user) = &mut authoritative else {
            unreachable!()
        };
        user.token_claims.expires_at = Some(clock.now() + Duration::hours(24));
    }
    let principal_resolver: Arc<dyn CurrentPrincipalResolver> = Arc::new(StaticResolver {
        principal: authoritative,
        active: active.clone(),
        clock: clock.clone(),
    });
    let authorization = Arc::new(AiRunAuthorization::new(
        Arc::new(RunIssuer {
            clock: clock.clone(),
            active: active.clone(),
        }),
        clock.clone(),
    ));
    let sessions = OrmAiSessionService::new(
        database.clone(),
        access_policy.clone(),
        protection_policy.clone(),
        content_protector.clone(),
    )
    .with_clock(clock.clone());
    let sessions = Arc::new(if extended {
        sessions.with_run_authorization(authorization.clone())
    } else {
        sessions
    });
    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(1), Duration::minutes(1), 16, 3, 3)
            .expect("run limits should validate"),
    );
    let dispositions = OrmAiRunDispositionService::new(
        database.clone(),
        access_policy,
        protection_policy,
        content_protector,
        principal_resolver,
        clock.clone(),
        AiRunDispositionLimits::default(),
    );
    let dispositions = if extended {
        dispositions.with_run_authorization(authorization)
    } else {
        dispositions
    };
    Fixture {
        sessions,
        runs,
        dispositions,
        owner,
        active,
        clock,
        extended,
    }
}

async fn fixture() -> Fixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    fixture_on(database, true).await
}

async fn session(fixture: &Fixture) -> AiSessionView {
    fixture
        .sessions
        .create_session(
            &fixture.owner,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "workspace".to_owned(),
                    id: "workspace-disposition".to_owned(),
                    tenant_id: Some("tenant-disposition".to_owned()),
                },
                title: None,
            },
        )
        .await
        .expect("session should create")
}

/// Drives one run to a terminal state with the supplied outcome/error code.
async fn failed_run(
    fixture: &Fixture,
    session_id: Uuid,
    final_state: AiRunState,
    outcome_code: &str,
    error_code: Option<&str>,
) -> SendAiMessagePayload {
    let sent = fixture
        .sessions
        .send_message(
            &fixture.owner,
            SendAiMessageInput {
                session_id,
                text: "Count my records".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should enqueue a run");
    let claimed = fixture
        .runs
        .claim_next("run-disposition-test-worker")
        .await
        .expect("claim should succeed")
        .expect("queued run should exist");
    if fixture.extended {
        assert_eq!(
            claimed.principal_reference().expires_at,
            Some(fixture.clock.now() + Duration::minutes(75))
        );
    }
    let running = fixture
        .runs
        .start(&claimed)
        .await
        .expect("run should start");
    fixture
        .runs
        .finish(
            &running,
            AiRunCompletion::new(
                final_state,
                outcome_code,
                error_code.map(str::to_owned),
                None,
            )
            .expect("completion should validate"),
        )
        .await
        .expect("terminal write should commit");
    sent
}

fn failure_record(page: &AiSessionEventPage, event_type: &str) -> serde_json::Value {
    let event = page
        .events
        .iter()
        .find(|event| event.event_type == event_type)
        .unwrap_or_else(|| panic!("{event_type} should be durable"));
    event.payload.0["failure"].clone()
}

#[tokio::test]
async fn retry_authors_a_new_run_over_the_same_message_and_is_idempotent() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;

    let client_request_id = Uuid::new_v4();
    let input = RetryAiRunInput {
        session_id: session.id,
        run_id: sent.run_id,
        client_request_id,
    };
    let first = fixture
        .dispositions
        .retry_run(&fixture.owner, input.clone())
        .await
        .expect("a proven-clean failure should admit a retry");
    assert_eq!(first.disposition, AiRunDisposition::Retried);
    assert_eq!(first.input_message_id, sent.message_id);
    let retry_run_id = first.retry_run_id.expect("retry should author a new run");
    assert_ne!(retry_run_id, sent.run_id);

    // Replaying the same key must not author a second run.
    let replay = fixture
        .dispositions
        .retry_run(&fixture.owner, input)
        .await
        .expect("the same idempotency key should replay");
    assert_eq!(replay.retry_run_id, Some(retry_run_id));
    assert_eq!(replay.decided_at, first.decided_at);

    // A different key for the same already-disposed run is refused.
    assert!(matches!(
        fixture
            .dispositions
            .retry_run(
                &fixture.owner,
                RetryAiRunInput {
                    session_id: session.id,
                    run_id: sent.run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await,
        Err(AiError::RetryRefused(AiRetryRefusalReason::AlreadyDisposed))
    ));

    // The new run is queued over the same durable user message and is claimable.
    let bootstrap = fixture
        .sessions
        .conversation_bootstrap(&fixture.owner, AiSessionId(session.id), 20, 20, 100)
        .await
        .expect("bootstrap should succeed");
    let queued = bootstrap
        .active_runs
        .iter()
        .find(|run| run.id == retry_run_id)
        .expect("the retry run should be active");
    assert_eq!(queued.state, "queued");
    assert_eq!(queued.input_message_id, sent.message_id);
    assert_eq!(
        bootstrap.messages.len(),
        1,
        "retry must not duplicate the prompt"
    );

    // The source run stays terminal: retry never resurrects it.
    let source = bootstrap
        .terminal_runs
        .iter()
        .find(|run| run.id == sent.run_id)
        .expect("the source run should stay terminal");
    assert_eq!(source.state, "failed");
    assert_eq!(source.failure_disposition, Some(AiRunDisposition::Retried));
    assert_eq!(queued.failure_disposition, None);
}

#[tokio::test]
async fn recovery_required_without_possible_provider_dispatch_admits_retry() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::RecoveryRequired,
        "provider_turn_uncertain",
        Some("provider_turn_uncertain"),
    )
    .await;

    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session.id), 0, 500)
        .await
        .expect("events should replay");
    let failure = failure_record(&page, "run_recovery_required");
    assert_eq!(failure["retryable"], serde_json::json!(true));
    assert_eq!(failure["admission"], serde_json::json!("allowed"));

    fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("committed absence of provider dispatch should admit retry");
}

#[test]
fn recovery_required_with_possible_provider_dispatch_remains_non_retryable() {
    assert_eq!(
        classify_run_retry(
            AiRunRetryEvidence {
                terminal: AiRunTerminalEvent::RecoveryRequired,
                produced_assistant_output: false,
                provider_dispatch_possible: true,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_turn_uncertain"),
        ),
        AiRunRetryAdmission::RefusedUncertain,
    );
}

/// A run that may have applied a consequential call is never retried, even when
/// no provider dispatch can be shown (#1600).
#[test]
fn recovery_required_with_a_possible_consequential_effect_remains_non_retryable() {
    for code in [Some("lease_expired_after_start"), None] {
        assert_eq!(
            classify_run_retry(
                AiRunRetryEvidence {
                    terminal: AiRunTerminalEvent::RecoveryRequired,
                    produced_assistant_output: false,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: true,
                },
                code,
            ),
            AiRunRetryAdmission::RefusedUncertain,
            "{code:?}"
        );
    }
}

#[tokio::test]
async fn recovery_required_still_admits_acknowledgement() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::RecoveryRequired,
        "provider_turn_uncertain",
        Some("provider_turn_uncertain"),
    )
    .await;

    let before = fixture
        .sessions
        .conversation_bootstrap(&fixture.owner, AiSessionId(session.id), 20, 20, 100)
        .await
        .unwrap();
    assert_eq!(before.terminal_runs[0].failure_disposition, None);

    let acknowledged = fixture
        .dispositions
        .acknowledge_run_failure(
            &fixture.owner,
            AcknowledgeAiRunFailureInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("dismissing a failure asserts nothing about re-execution safety");
    assert_eq!(acknowledged.disposition, AiRunDisposition::Acknowledged);
    assert!(acknowledged.retry_run_id.is_none());
    // Dismissing the failure notice does not rewrite historical activity.
    let activity = listed_activity(&fixture).await;
    assert_eq!(activity.state, Some(AiSessionActivityState::Error));
    assert_eq!(activity.run_id, Some(sent.run_id));
    let after = fixture
        .sessions
        .conversation_bootstrap(&fixture.owner, AiSessionId(session.id), 20, 20, 100)
        .await
        .unwrap();
    let source = after
        .terminal_runs
        .iter()
        .find(|run| run.id == sent.run_id)
        .unwrap();
    assert_eq!(source.state, "recovery_required");
    assert_eq!(
        source.failure_disposition,
        Some(AiRunDisposition::Acknowledged)
    );
    let replay = fixture
        .sessions
        .session_event_page(
            &fixture.owner,
            AiSessionId(session.id),
            before.watermark,
            100,
        )
        .await
        .unwrap();
    let decision = replay
        .events
        .iter()
        .find(|event| event.event_type == "run_failure_acknowledged")
        .unwrap();
    assert_eq!(
        decision.payload.0["sourceRunId"],
        serde_json::json!(sent.run_id)
    );
    assert_eq!(decision.payload.0["disposition"], "acknowledged");
    assert!(decision.sequence <= after.watermark);

    // Audit history survives the dismissal.
    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session.id), 0, 500)
        .await
        .expect("events should replay");
    assert!(
        page.events
            .iter()
            .any(|event| event.event_type == "run_recovery_required")
    );
    assert!(
        page.events
            .iter()
            .any(|event| event.event_type == "run_failure_acknowledged")
    );
}

#[tokio::test]
async fn an_unclassified_failure_is_not_retryable() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "worker_stopped",
        None,
    )
    .await;

    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session.id), 0, 500)
        .await
        .expect("events should replay");
    let failure = failure_record(&page, "run_failed");
    assert_eq!(failure["retryable"], serde_json::json!(false));
    assert_eq!(failure["admission"], serde_json::json!("refused_uncertain"));
    assert_eq!(failure["code"], serde_json::Value::Null);

    assert!(matches!(
        fixture
            .dispositions
            .retry_run(
                &fixture.owner,
                RetryAiRunInput {
                    session_id: session.id,
                    run_id: sent.run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await,
        Err(AiError::RetryRefused(AiRetryRefusalReason::Uncertain))
    ));
}

#[tokio::test]
async fn an_initial_planning_failure_records_its_error_class_and_admits_retry() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let code = "supervised_initial_plan_failed:budget_denied";
    let sent = failed_run(&fixture, session.id, AiRunState::Failed, code, Some(code)).await;

    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session.id), 0, 500)
        .await
        .expect("events should replay");
    let failure = failure_record(&page, "run_failed");
    assert_eq!(failure["code"], serde_json::json!(code));
    assert_eq!(failure["retryable"], serde_json::json!(true));
    assert_eq!(failure["admission"], serde_json::json!("allowed"));

    fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("a planning failure without provider dispatch should admit retry");
}

#[tokio::test]
async fn a_legacy_initial_plan_invalid_failure_admits_retry() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let code = "supervised_initial_plan_invalid";
    failed_run(&fixture, session.id, AiRunState::Failed, code, Some(code)).await;

    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session.id), 0, 500)
        .await
        .expect("events should replay");
    let failure = failure_record(&page, "run_failed");
    assert_eq!(failure["admission"], serde_json::json!("allowed"));
}

#[test]
fn initial_planning_failure_codes_require_evidence_and_known_shapes() {
    let evidence = |provider_dispatch_possible| AiRunRetryEvidence {
        terminal: AiRunTerminalEvent::Failed,
        produced_assistant_output: false,
        provider_dispatch_possible,
        consequential_tool_dispatch_possible: false,
    };
    for code in [
        "supervised_initial_plan_failed",
        "supervised_initial_plan_failed:egress_denied",
        "supervised_initial_plan_phase_invalid",
        "supervised_initial_plan_invalid",
        "initial_plan_failed:invalid_configuration",
        "initial_plan_phase_invalid",
    ] {
        assert!(is_initial_planning_failure_code(code), "{code}");
        assert_eq!(
            classify_run_retry(evidence(false), Some(code)),
            AiRunRetryAdmission::Allowed,
            "{code}"
        );
        // An earlier possible dispatch keeps the fail-closed refusal.
        assert_eq!(
            classify_run_retry(evidence(true), Some(code)),
            AiRunRetryAdmission::RefusedUncertain,
            "{code}"
        );
    }
    for code in [
        "supervised_continuation_plan_failed:budget_denied",
        "automatic_continuation_plan_failed:conflict",
        "continuation_plan_failed:conflict",
        "supervised_initial_plan_phase_invalid:conflict",
        "supervised_initial_plan_failed:",
        "supervised_initial_plan_failed:Budget",
        "supervised_initial_plan_failed:a:b",
    ] {
        assert!(!is_initial_planning_failure_code(code), "{code}");
        assert_eq!(
            classify_run_retry(evidence(false), Some(code)),
            AiRunRetryAdmission::RefusedUncertain,
            "{code}"
        );
    }
}

#[tokio::test]
async fn a_revoked_principal_cannot_dispose_of_a_failure() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;
    fixture.active.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .dispositions
            .retry_run(
                &fixture.owner,
                RetryAiRunInput {
                    session_id: session.id,
                    run_id: sent.run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await,
        Err(AiError::ReauthorizationFailed)
    ));
}

/// Work item 3: a failed run's terminal event and its bounded failure record
/// must survive a host restart and replay to a reconnecting client.
#[tokio::test]
async fn failed_run_events_replay_with_their_failure_record_after_restart() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("run-disposition.sqlite");
    let url = format!("sqlite://{}?mode=rwc", path.display());

    let session_id;
    let run_id;
    {
        let database = Database::<SqliteBackend>::connect_sqlite(&url)
            .await
            .expect("database opens");
        let fixture = fixture_on(database, true).await;
        let view = session(&fixture).await;
        session_id = view.id;
        run_id = failed_run(
            &fixture,
            session_id,
            AiRunState::Failed,
            "agent_rule_budget_exceeded",
            Some("agent_rule_budget_exceeded"),
        )
        .await
        .run_id;
    }

    // Fresh process: new handles, no in-memory state carried over.
    let database = Database::<SqliteBackend>::connect_sqlite(&url)
        .await
        .expect("database reopens");
    let fixture = fixture_on(database, false).await;
    let page = fixture
        .sessions
        .session_event_page(&fixture.owner, AiSessionId(session_id), 0, 500)
        .await
        .expect("durable events should replay after a restart");
    assert!(!page.reset_required);
    let failure = failure_record(&page, "run_failed");
    assert_eq!(failure["version"], serde_json::json!(1));
    assert_eq!(failure["ok"], serde_json::json!(false));
    assert_eq!(failure["retryable"], serde_json::json!(true));
    assert_eq!(failure["admission"], serde_json::json!("allowed"));
    assert_eq!(
        failure["code"],
        serde_json::json!("agent_rule_budget_exceeded")
    );

    // The flag is authoritative: the retry it advertises is actually admitted.
    let disposition = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id,
                run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("an advertised retryable failure must be retryable");
    assert_eq!(disposition.disposition, AiRunDisposition::Retried);
}

#[tokio::test]
async fn run_authorization_is_persisted_and_explicit_retry_gets_a_fresh_deadline() {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let fixture = fixture_on_with_authorization(database, true, true).await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;
    // A new request an hour later has a fresh browser credential. Its retry must
    // get a new host-issued run deadline rather than resurrecting the old one.
    fixture.clock.advance_seconds(3600);
    let mut fresh = fixture.owner.clone();
    let AuthPrincipal::User(user) = &mut fresh else {
        unreachable!()
    };
    user.token_claims.expires_at = Some(fixture.clock.now() + Duration::minutes(5));
    let result = fixture
        .dispositions
        .retry_run(
            &fresh,
            RetryAiRunInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    let lease = fixture
        .runs
        .claim_next("retry-worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.run_id().0, result.retry_run_id.unwrap());
    assert_eq!(
        lease.principal_reference().expires_at,
        Some(fixture.clock.now() + Duration::minutes(75))
    );
    fixture.active.store(false, Ordering::SeqCst);
    assert!(
        fixture
            .dispositions
            .retry_run(
                &fresh,
                RetryAiRunInput {
                    session_id: session.id,
                    run_id: sent.run_id,
                    client_request_id: Uuid::new_v4(),
                }
            )
            .await
            .is_err()
    );
}

struct FrozenSelection;
#[async_trait]
impl AiSessionExecutionSelectionResolver for FrozenSelection {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: Option<&AiSessionExecutionSelectionInput>,
    ) -> Result<AiSessionExecutionSelection, AiError> {
        AiSessionExecutionSelection::new(
            ProviderKind::LocalHarness,
            "grok_acp",
            "historical-model",
            ModelReasoningEffort::Ultra,
        )
    }
}

#[tokio::test]
async fn owner_retry_preserves_the_original_execution_selection_snapshot() {
    let mut fixture = fixture().await;
    fixture.sessions = Arc::new(
        OrmAiSessionService::new(
            fixture.sessions.database().clone(),
            Arc::new(AllowAll),
            Arc::new(ProtectionPolicy),
            Arc::new(DatabaseManagedContentProtector),
        )
        .with_clock(fixture.clock.clone())
        .with_execution_selection_resolver(Arc::new(FrozenSelection)),
    );
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;
    let retried = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    let lease = fixture
        .runs
        .claim_next("selected-retry")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(Some(lease.run_id().0), retried.retry_run_id);
    let reader = OrmAiRunExecutionSelectionReader::new(
        fixture.sessions.database().clone(),
        Arc::new(StaticResolver {
            principal: fixture.owner.clone(),
            active: fixture.active.clone(),
            clock: fixture.clock.clone(),
        }),
        Arc::new(AllowAll),
        fixture.clock.clone(),
    );
    assert_eq!(
        reader.selection_for_run(&lease).await.unwrap(),
        session.execution_selection.unwrap()
    );
}

async fn listed_activity(fixture: &Fixture) -> AiSessionActivity {
    fixture
        .sessions
        .sessions(
            &fixture.owner,
            graphql_orm::graphql::pagination::KeysetConnectionInput {
                first: Some(50),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .unwrap()
        .activity_snapshot
        .sessions
        .into_iter()
        .next()
        .unwrap()
}

#[tokio::test]
async fn session_activity_tracks_retries_new_input_and_ignores_late_old_completion() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let original = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;
    assert_eq!(
        listed_activity(&fixture).await.state,
        Some(AiSessionActivityState::Error)
    );
    let first = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: original.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap()
        .retry_run_id
        .unwrap();
    let activity = listed_activity(&fixture).await;
    assert_eq!(activity.run_id, Some(first));
    assert_eq!(activity.state, Some(AiSessionActivityState::Working));
    assert_eq!(activity.input_message_sequence, Some(1));
    let first_lease = fixture
        .runs
        .claim_next("activity-retry")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first_lease.run_id().0, first);
    let first_lease = fixture.runs.start(&first_lease).await.unwrap();
    fixture
        .runs
        .finish(
            &first_lease,
            AiRunCompletion::new(
                AiRunState::Failed,
                "agent_rule_budget_exceeded",
                Some("agent_rule_budget_exceeded".to_owned()),
                None,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let second = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: first,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap()
        .retry_run_id
        .unwrap();
    assert_eq!(listed_activity(&fixture).await.run_id, Some(second));
    let second_lease = fixture
        .runs
        .claim_next("activity-retry-two")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second_lease.run_id().0, second);
    let second_lease = fixture.runs.start(&second_lease).await.unwrap();
    let newest = fixture
        .sessions
        .send_message(
            &fixture.owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "A new input takes precedence".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .unwrap();
    fixture
        .runs
        .finish(
            &second_lease,
            AiRunCompletion::new(AiRunState::Completed, "complete", None, None).unwrap(),
        )
        .await
        .unwrap();
    let activity = listed_activity(&fixture).await;
    assert_eq!(activity.run_id, Some(newest.run_id));
    assert_eq!(activity.input_message_sequence, Some(2));
    assert_eq!(activity.state, Some(AiSessionActivityState::Working));
    let lease = fixture
        .runs
        .claim_next("newer-input-failure")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.run_id().0, newest.run_id);
    let lease = fixture.runs.start(&lease).await.unwrap();
    fixture
        .runs
        .finish(
            &lease,
            AiRunCompletion::new(
                AiRunState::Failed,
                "agent_rule_budget_exceeded",
                Some("agent_rule_budget_exceeded".to_owned()),
                None,
            )
            .unwrap(),
        )
        .await
        .unwrap();
    fixture
        .sessions
        .send_message(
            &fixture.owner,
            SendAiMessageInput {
                session_id: session.id,
                text: "Third input".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        listed_activity(&fixture).await.input_message_sequence,
        Some(3)
    );
    let older_input_retry = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: newest.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap()
        .retry_run_id
        .unwrap();
    let activity = listed_activity(&fixture).await;
    assert_eq!(activity.run_id, Some(older_input_retry));
    assert_eq!(activity.input_message_sequence, Some(2));
    assert_eq!(activity.state, Some(AiSessionActivityState::Working));
}

#[tokio::test]
async fn retry_refusal_reaches_the_graphql_mutation_response() {
    use async_graphql::{EmptySubscription, Request, Schema};
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "worker_stopped",
        None,
    )
    .await;
    let service: Arc<dyn AiRunDispositionService> = Arc::new(fixture.dispositions);
    let schema = Schema::build(AiQueryRoot, AiMutationRoot, EmptySubscription)
        .data(service)
        .finish();
    #[cfg(not(graphql_case_pascal))]
    let mutation = format!(
        "mutation {{ retryAiRun(input: {{sessionId: \"{}\", runId: \"{}\", clientRequestId: \"{}\"}}) {{ runId }} }}",
        session.id,
        sent.run_id,
        Uuid::new_v4()
    );
    #[cfg(graphql_case_pascal)]
    let mutation = format!(
        "mutation {{ RetryAiRun(Input: {{SessionId: \"{}\", RunId: \"{}\", ClientRequestId: \"{}\"}}) {{ RunId }} }}",
        session.id,
        sent.run_id,
        Uuid::new_v4()
    );
    let response = serde_json::to_value(
        schema
            .execute(Request::new(mutation).data(fixture.owner))
            .await,
    )
    .unwrap();
    assert_eq!(
        response["errors"][0]["extensions"],
        serde_json::json!({"code":"AI_CONFLICT", "retryRefusal":"uncertain"})
    );
}

#[test]
fn a_clean_last_turn_does_not_prove_the_whole_run_was_unstarted() {
    for code in ["provider_pre_transport_failed", "provider_budget_denied"] {
        for dispatch_possible in [false, true] {
            assert_eq!(
                classify_run_retry(
                    AiRunRetryEvidence {
                        terminal: AiRunTerminalEvent::Failed,
                        produced_assistant_output: false,
                        provider_dispatch_possible: dispatch_possible,
                        consequential_tool_dispatch_possible: false,
                    },
                    Some(code)
                ),
                if dispatch_possible {
                    AiRunRetryAdmission::RefusedUncertain
                } else {
                    AiRunRetryAdmission::Allowed
                },
            );
        }
    }
}

/// A run whose checkpoint could not be adopted called a provider, and may have
/// changed something. Budget rows that cannot be read do not say otherwise.
#[test]
fn a_run_with_an_unadopted_checkpoint_is_never_retried() {
    for (produced_assistant_output, expected) in [
        (false, AiRunRetryAdmission::RefusedUncertain),
        (true, AiRunRetryAdmission::RefusedAlreadyAnswered),
    ] {
        assert_eq!(
            classify_run_retry(
                AiRunRetryEvidence {
                    terminal: AiRunTerminalEvent::RecoveryRequired,
                    produced_assistant_output,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: false,
                },
                Some("checkpoint_adoption_retry_exhausted"),
            ),
            expected
        );
    }
}

/// A failure code describes the last turn only. Whatever it is, a consequential
/// call anywhere in the run prevents the retry.
#[test]
fn no_failure_code_outweighs_a_possible_consequential_effect() {
    for code in [
        Some("provider_session_cleanup_unavailable"),
        Some("provider_budget_denied"),
        Some("provider_pre_transport_failed"),
        Some("agent_rule_budget_exceeded"),
        Some("agent_rule_changed_after_provider"),
        Some("agent_turn_limit_reached"),
        Some("provider_unavailable"),
        Some("provider_rate_limited"),
        Some("provider_request_rejected"),
        Some("provider_native_item_rejected"),
        Some("runtime_not_ready"),
        Some("supervised_initial_plan_failed:egress_denied"),
        Some("initial_plan_failed"),
        Some("unclassified_failure"),
        None,
    ] {
        for (produced_assistant_output, expected) in [
            (false, AiRunRetryAdmission::RefusedUncertain),
            (true, AiRunRetryAdmission::RefusedAlreadyAnswered),
        ] {
            assert_eq!(
                classify_run_retry(
                    AiRunRetryEvidence {
                        terminal: AiRunTerminalEvent::Failed,
                        produced_assistant_output,
                        provider_dispatch_possible: false,
                        consequential_tool_dispatch_possible: true,
                    },
                    code,
                ),
                expected,
                "{code:?}"
            );
        }
    }
}

#[tokio::test]
async fn delegated_request_principal_cannot_dispose_of_a_failure() {
    let fixture = fixture().await;
    let session = session(&fixture).await;
    let sent = failed_run(
        &fixture,
        session.id,
        AiRunState::Failed,
        "agent_rule_budget_exceeded",
        Some("agent_rule_budget_exceeded"),
    )
    .await;
    let AuthPrincipal::User(user) = fixture.owner.clone() else {
        unreachable!("disposition fixture owner is a user session")
    };
    let mut delegated = user.clone();
    delegated.token_claims.grant_kind =
        Some(agql_auth::AccessTokenGrantKind::SessionBoundDelegation);
    delegated.token_claims.actor = Some(agql_auth::ActorIdentity {
        sub: "ai-coordinator".to_owned(),
        amr: vec!["service".to_owned()],
    });
    let mut sessionless = user;
    sessionless.token_claims.grant_kind = Some(agql_auth::AccessTokenGrantKind::Sessionless);
    for refused in [
        AuthPrincipal::User(delegated),
        AuthPrincipal::User(sessionless),
    ] {
        assert!(matches!(
            fixture
                .dispositions
                .retry_run(
                    &refused,
                    RetryAiRunInput {
                        session_id: session.id,
                        run_id: sent.run_id,
                        client_request_id: Uuid::new_v4(),
                    },
                )
                .await,
            Err(AiError::ReauthorizationFailed)
        ));
        assert!(matches!(
            fixture
                .dispositions
                .acknowledge_run_failure(
                    &refused,
                    AcknowledgeAiRunFailureInput {
                        session_id: session.id,
                        run_id: sent.run_id,
                        client_request_id: Uuid::new_v4(),
                    },
                )
                .await,
            Err(AiError::ReauthorizationFailed)
        ));
    }

    // Durable state is unchanged: no disposition record and no retry run.
    let bootstrap = fixture
        .sessions
        .conversation_bootstrap(&fixture.owner, AiSessionId(session.id), 20, 20, 100)
        .await
        .expect("bootstrap should succeed");
    assert!(
        bootstrap.active_runs.is_empty(),
        "a refused retry must not author a run"
    );
    let source = bootstrap
        .terminal_runs
        .iter()
        .find(|run| run.id == sent.run_id)
        .expect("the source run should stay terminal");
    assert_eq!(source.state, "failed");
    assert_eq!(source.failure_disposition, None);
    // The owner can still dispose of it, so no refused attempt claimed it.
    let retried = fixture
        .dispositions
        .retry_run(
            &fixture.owner,
            RetryAiRunInput {
                session_id: session.id,
                run_id: sent.run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("the owner's own session should still admit the retry");
    assert_eq!(retried.disposition, AiRunDisposition::Retried);
}
