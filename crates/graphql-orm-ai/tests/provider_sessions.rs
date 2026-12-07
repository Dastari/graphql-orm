//! Durable provider session binding, resume, and cleanup.

#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_graphql::Schema;
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    ApplyOptions, ColumnBackupPolicy, MigrationStep, OrmSchemaModule, SchemaModuleCatalog,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

struct ToggleAccess(Arc<AtomicBool>);

#[async_trait]
impl AiAccessPolicy for ToggleAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            AiAccessDecision::allow("provider-session-test", "v1")
        } else {
            AiAccessDecision::deny("permission_removed", "v1")
        }
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        if self.0.load(Ordering::SeqCst) {
            AiAccessDecision::allow("provider-session-test", "v1")
        } else {
            AiAccessDecision::deny("permission_removed", "v1")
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
        Ok(protection_policy(scope.clone()))
    }
}

fn protection_policy(scope: AiScope) -> AiContentProtectionPolicy {
    AiContentProtectionPolicy {
        scope,
        mode: AiContentProtectionMode::DatabaseManaged,
        key_policy_reference: None,
        version: 1,
        ready: true,
    }
}

struct PrincipalResolver {
    principals: Arc<RwLock<BTreeMap<String, AuthPrincipal>>>,
    active: Arc<AtomicBool>,
    clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for PrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if !self.active.load(Ordering::SeqCst) {
            return Err(agql_auth::AuthError::Forbidden);
        }
        let principal = self
            .principals
            .read()
            .expect("principal test store should be available")
            .get(&reference.subject)
            .cloned()
            .ok_or(agql_auth::AuthError::Forbidden)?;
        ResolvedPrincipal::new(reference.clone(), principal, self.clock.now())
    }
}

fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-provider-session".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

struct ProviderSessionFixture {
    sessions: OrmAiSessionService,
    runs: OrmAiRunService,
    cancellation: Arc<OrmAiRunCancellationService>,
    provider_sessions: OrmAiProviderSessionService,
    owner: AuthPrincipal,
    other: AuthPrincipal,
    access_allowed: Arc<AtomicBool>,
    principal_active: Arc<AtomicBool>,
    principals: Arc<RwLock<BTreeMap<String, AuthPrincipal>>>,
    clock: Arc<FixedClock>,
}

async fn provider_session_fixture() -> ProviderSessionFixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "provider-session-lifecycle-v1",
            "provider session lifecycle",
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

    let owner = principal("provider-session-owner");
    let other = principal("provider-session-other");
    let clock = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
    let access_allowed = Arc::new(AtomicBool::new(true));
    let principal_active = Arc::new(AtomicBool::new(true));
    let access_policy: Arc<dyn AiAccessPolicy> = Arc::new(ToggleAccess(access_allowed.clone()));
    let protection_resolver: Arc<dyn AiContentProtectionPolicyResolver> =
        Arc::new(ProtectionPolicy);
    let content_protector: Arc<dyn AiContentProtector> = Arc::new(DatabaseManagedContentProtector);
    let principals = Arc::new(RwLock::new(BTreeMap::from([
        ("provider-session-owner".to_owned(), owner.clone()),
        ("provider-session-other".to_owned(), other.clone()),
    ])));
    let principal_resolver: Arc<dyn CurrentPrincipalResolver> = Arc::new(PrincipalResolver {
        principals: principals.clone(),
        active: principal_active.clone(),
        clock: clock.clone(),
    });
    let sessions = OrmAiSessionService::new(
        database.clone(),
        access_policy.clone(),
        protection_resolver.clone(),
        content_protector.clone(),
    )
    .with_clock(clock.clone());
    let cancellation_hub =
        Arc::new(AiRunCancellationHub::new(32).expect("cancellation hub should validate"));
    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        // Keep the run fence live while tests advance through cleanup backoff.
        AiRunServiceLimits::new(Duration::days(2), Duration::minutes(1), 16, 3, 3)
            .expect("run limits should validate"),
    )
    .with_cancellation_hub(cancellation_hub.clone());
    let cancellation = Arc::new(OrmAiRunCancellationService::new(
        database.clone(),
        access_policy.clone(),
        protection_resolver.clone(),
        content_protector.clone(),
        principal_resolver.clone(),
        clock.clone(),
        AiRunCancellationLimits::default(),
        cancellation_hub,
    ));
    let provider_sessions = OrmAiProviderSessionService::new(
        database,
        access_policy,
        protection_resolver,
        content_protector,
        principal_resolver,
        clock.clone(),
        AiProviderSessionLimits::default(),
        Duration::minutes(5),
    )
    .expect("provider-session service should validate");
    ProviderSessionFixture {
        sessions,
        runs,
        cancellation,
        provider_sessions,
        owner,
        other,
        access_allowed,
        principal_active,
        principals,
        clock,
    }
}

async fn active_run(
    fixture: &ProviderSessionFixture,
    principal: &AuthPrincipal,
    scope_id: &str,
) -> AiRunLease {
    let session = fixture
        .sessions
        .create_session(
            principal,
            CreateAiSessionInput {
                execution_selection: None,
                scope: AiScopeInput {
                    kind: "workspace".to_owned(),
                    id: scope_id.to_owned(),
                    tenant_id: Some("tenant-provider-session".to_owned()),
                },
                title: None,
            },
        )
        .await
        .expect("session should create");
    fixture
        .sessions
        .send_message(
            principal,
            SendAiMessageInput {
                session_id: session.id,
                text: "Start a retained provider turn".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("message should enqueue a run");
    let claimed = fixture
        .runs
        .claim_next("provider-session-test-worker")
        .await
        .expect("claim should succeed")
        .expect("queued run should exist");
    fixture
        .runs
        .start(&claimed)
        .await
        .expect("run should start")
}

async fn next_active_run(
    fixture: &ProviderSessionFixture,
    principal: &AuthPrincipal,
    session_id: AiSessionId,
) -> AiRunLease {
    fixture
        .sessions
        .send_message(
            principal,
            SendAiMessageInput {
                session_id: session_id.0,
                text: "Continue from authoritative durable history".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: Vec::new(),
            },
        )
        .await
        .expect("later message should enqueue a run");
    let claimed = fixture
        .runs
        .claim_next("provider-session-test-worker")
        .await
        .expect("later claim should succeed")
        .expect("later queued run should exist");
    fixture
        .runs
        .start(&claimed)
        .await
        .expect("later run should start")
}

#[test]
fn provider_session_cursor_is_private_redacted_schema_state() {
    let module = AiSchemaModule;
    let catalog = SchemaModuleCatalog::compose(&[&module]).expect("AI module should validate");
    let metadata = catalog
        .entities()
        .iter()
        .find(|entity| entity.table_name == "graphql_orm_ai_provider_session_bindings")
        .expect("provider-session binding metadata should exist");
    let table = catalog
        .schema_model()
        .tables
        .into_iter()
        .find(|table| table.table_name == "graphql_orm_ai_provider_session_bindings")
        .expect("provider-session binding table should exist");

    assert!(
        table
            .indexes
            .iter()
            .any(|index| { index.is_unique && index.columns == ["session_id"] })
    );
    assert!(
        table
            .columns
            .iter()
            .any(|column| { column.name == "protected_cursor" && column.nullable })
    );
    for column_name in [
        "parked_wait_kind",
        "parked_wait_id",
        "park_generation",
        "parked_source_checkpoint_id",
        "parked_source_checkpoint_fingerprint",
        "parked_checkpoint_id",
        "parked_checkpoint_fingerprint",
        "parked_continuation_fingerprint",
        "parked_confirmed_at",
        "parked_expires_at",
        "parked_reclaimed_at",
    ] {
        assert!(
            table
                .columns
                .iter()
                .any(|column| column.name == column_name),
            "parked-wait column {column_name} must remain private durable state",
        );
    }
    assert!(table.indexes.iter().any(|index| {
        index.name == "idx_graphql_orm_ai_provider_sessions_parked_wait"
            && index.columns == ["state", "parked_expires_at", "updated_at", "id"]
    }));
    assert_eq!(
        metadata
            .fields
            .iter()
            .find(|field| field.name == "protected_cursor")
            .expect("protected cursor metadata should exist")
            .backup_policy,
        ColumnBackupPolicy::Redact
    );

    let sdl = Schema::build(AiQueryRoot, AiMutationRoot, AiSubscriptionRoot)
        .finish()
        .sdl();
    for forbidden in [
        "AiProviderSessionCursor",
        "AiProviderSessionBinding",
        "providerSessionCursor",
        "providerSessionBindings",
        "graphqlOrmAiProviderSessionBindings",
    ] {
        assert!(
            !sdl.contains(forbidden),
            "private provider cursor surface leaked through {forbidden}"
        );
    }
}

#[tokio::test]
async fn provider_session_schema_is_additive_and_idempotent_on_sqlite() {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = AiSchemaModule;
    let initial = database
        .schema()
        .plan_migration_to_entities(
            "provider-session-schema-v1",
            "provider session schema",
            module.entities(),
        )
        .await
        .expect("provider-session schema should plan");
    assert!(
        initial.steps.iter().any(|step| {
            matches!(
                &step.step,
                MigrationStep::CreateTable(table)
                    if table.table_name == "graphql_orm_ai_provider_session_bindings"
            )
        }),
        "provider-session table must be part of the additive migration"
    );
    database
        .schema()
        .apply_migration(&initial, ApplyOptions::default())
        .await
        .expect("provider-session schema should apply");
    graphql_orm_ai::OrmAiRuntimeRecoveryService::new(
        database.clone(),
        std::sync::Arc::new(agql_auth::SystemClock),
    )
    .readiness_proof()
    .await
    .expect("a test store should record its first live epoch");

    let repeated = database
        .schema()
        .plan_migration_to_entities(
            "provider-session-schema-v2",
            "provider session schema idempotency",
            module.entities(),
        )
        .await
        .expect("identical schema should replan");
    assert!(repeated.steps.is_empty() && repeated.statements.is_empty());
}

#[tokio::test]
async fn provider_session_cursor_is_owner_run_fenced_revocable_and_exactly_cleaned() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let owner_run = active_run(&fixture, &owner, "owner-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let claim = fixture
        .provider_sessions
        .bind_for_run(
            &owner_run,
            AiProviderSessionBindRequest::new(
                descriptor,
                AiProviderSessionCursor::new("codex.thread", "thread-owner-1")
                    .expect("cursor should validate"),
                "c".repeat(64),
                Some(fixture.clock.now() + Duration::hours(1)),
            )
            .expect("bind request should validate"),
        )
        .await
        .expect("empty provider session should bind to the exact run");
    assert_eq!(claim.session_id(), owner_run.session_id());
    assert_eq!(claim.run_id(), owner_run.run_id());
    assert_eq!(claim.through_message_sequence(), 0);

    let opened = fixture
        .provider_sessions
        .open_for_run(&owner_run, &claim)
        .await
        .expect("current owner should open the exact protected cursor");
    assert_eq!(opened.cursor().kind(), "codex.thread");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "thread-owner-1"
    );

    let other = fixture.other.clone();
    let other_run = active_run(&fixture, &other, "other-workspace").await;
    assert!(matches!(
        fixture
            .provider_sessions
            .open_for_run(&other_run, &claim)
            .await,
        Err(AiError::Conflict | AiError::NotFound | AiError::ReauthorizationFailed)
    ));

    fixture.access_allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .provider_sessions
            .open_for_run(&owner_run, &claim)
            .await,
        Err(AiError::Forbidden)
    ));
    fixture.access_allowed.store(true, Ordering::SeqCst);
    fixture.principal_active.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .provider_sessions
            .open_for_run(&owner_run, &claim)
            .await,
        Err(AiError::ReauthorizationFailed)
    ));
    fixture.principal_active.store(true, Ordering::SeqCst);

    let renewed = fixture
        .provider_sessions
        .heartbeat(&owner_run, &claim)
        .await
        .expect("current exact claim should renew");
    assert!(matches!(
        fixture
            .provider_sessions
            .open_for_run(&owner_run, &claim)
            .await,
        Err(AiError::Conflict)
    ));
    fixture
        .provider_sessions
        .require_cleanup(&renewed, "provider_session_cancelled")
        .await
        .expect("exact claim should become permanently non-resumable");
    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("provider-session-cleanup-worker")
        .await
        .expect("cleanup claim should succeed")
        .expect("invalidated binding should need cleanup");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("exact cleanup claim should open only its protected cursor");
    assert_eq!(
        deletion.cursor().expose_to_provider_adapter(),
        "thread-owner-1"
    );
    let absence = AiProviderSessionAbsenceProof::for_request(&deletion, fixture.clock.now());
    fixture
        .provider_sessions
        .complete_cleanup(&cleanup, absence)
        .await
        .expect("exact provider-absence proof should tombstone the binding");
    assert!(
        fixture
            .provider_sessions
            .claim_cleanup("provider-session-cleanup-worker")
            .await
            .expect("empty cleanup scan should succeed")
            .is_none()
    );
    assert!(matches!(
        fixture
            .provider_sessions
            .open_for_run(&owner_run, &renewed)
            .await,
        Err(AiError::NotFound | AiError::Conflict)
    ));
}

#[tokio::test]
async fn settled_interrupt_advances_the_durable_watermark_and_reuses_the_thread() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let interrupted = active_run(&fixture, &owner, "settled-interrupt-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let initial_fingerprint = "c".repeat(64);
    let claim = fixture
        .provider_sessions
        .bind_for_run(
            &interrupted,
            AiProviderSessionBindRequest::new(
                descriptor.clone(),
                AiProviderSessionCursor::new("codex.thread", "settled-interrupt-thread")
                    .expect("cursor should validate"),
                initial_fingerprint.clone(),
                Some(fixture.clock.now() + Duration::hours(1)),
            )
            .expect("bind request should validate"),
        )
        .await
        .expect("empty provider thread should bind to the interrupted run");
    assert_eq!(claim.through_message_sequence(), 0);

    fixture
        .cancellation
        .request_cancellation(
            &owner,
            CancelAiRunInput {
                session_id: interrupted.session_id().0,
                run_id: interrupted.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner cancellation should become durable");

    assert!(matches!(
        fixture
            .provider_sessions
            .settle_interrupted_turn(&interrupted, AiRunInterruptSettlement::RequestedUnsettled,)
            .await,
        Err(AiError::Conflict)
    ));
    let settled = fixture
        .provider_sessions
        .settle_interrupted_turn(&interrupted, AiRunInterruptSettlement::Settled)
        .await
        .expect("exact cancelled run with no output should settle");
    assert_eq!(settled.state(), AiProviderSessionState::Active);
    assert_eq!(settled.through_message_sequence(), 1);
    assert_ne!(settled.transcript_fingerprint(), initial_fingerprint);

    let next = next_active_run(&fixture, &owner, interrupted.session_id()).await;
    let resumed = fixture
        .provider_sessions
        .claim_for_run(&next, &descriptor, settled.transcript_fingerprint())
        .await
        .expect("the next run should claim the same settled provider thread");
    assert_eq!(resumed.through_message_sequence(), 1);
    let opened = fixture
        .provider_sessions
        .open_for_run(&next, &resumed)
        .await
        .expect("the retained cursor should reopen under the next exact fence");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "settled-interrupt-thread"
    );
}

#[tokio::test]
async fn changed_active_plan_is_cleaned_and_rebound_without_stranding_the_run() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let first = active_run(&fixture, &owner, "changed-plan-workspace").await;
    let original_descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "retained-runtime/v2",
        "b".repeat(64),
    )
    .expect("original descriptor should validate");
    fixture
        .provider_sessions
        .bind_for_run(
            &first,
            AiProviderSessionBindRequest::new(
                original_descriptor,
                AiProviderSessionCursor::new("retained.thread", "original-thread")
                    .expect("original cursor should validate"),
                "c".repeat(64),
                None,
            )
            .expect("original bind request should validate"),
        )
        .await
        .expect("original retained thread should bind");
    fixture
        .cancellation
        .request_cancellation(
            &owner,
            CancelAiRunInput {
                session_id: first.session_id().0,
                run_id: first.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner cancellation should become durable");
    fixture
        .provider_sessions
        .settle_interrupted_turn(&first, AiRunInterruptSettlement::Settled)
        .await
        .expect("settled empty turn should release the original thread");

    let next = next_active_run(&fixture, &owner, first.session_id()).await;
    let changed_descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "d".repeat(64),
        "retained-runtime/v2",
        "e".repeat(64),
    )
    .expect("changed descriptor should validate");
    let changed_plan = AiProviderSessionTurnPlan::new(changed_descriptor.clone(), "f".repeat(64))
        .expect("changed plan should validate");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&next, &changed_plan)
            .await
            .expect("changed active plan should converge into cleanup"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupRequired)
    ));

    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("changed-plan-cleanup-worker")
        .await
        .expect("cleanup claim should succeed")
        .expect("changed active plan should require deletion");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("old cursor should open only for deletion");
    assert_eq!(
        deletion.cursor().expose_to_provider_adapter(),
        "original-thread"
    );
    fixture
        .provider_sessions
        .schedule_cleanup_retry(
            &cleanup,
            Duration::seconds(1),
            "provider_delete_unavailable",
        )
        .await
        .expect("transient deletion failure should retain the cleanup origin");
    fixture.clock.advance_seconds(61);
    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("changed-plan-cleanup-worker")
        .await
        .expect("cleanup retry claim should succeed")
        .expect("backoff expiry should expose the same deletion");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("retried cleanup cursor should open");
    fixture
        .provider_sessions
        .complete_cleanup(
            &cleanup,
            AiProviderSessionAbsenceProof::for_request(&deletion, fixture.clock.now()),
        )
        .await
        .expect("exact absence should tombstone the old cursor");

    let authorization = match fixture
        .provider_sessions
        .disposition_for_run(&next, &changed_plan)
        .await
        .expect("the same pre-dispatch run should receive rebind authority")
    {
        AiProviderSessionRunDisposition::RebindAllowed(authorization) => *authorization,
        other => panic!("expected same-run rebind authority, got {other:?}"),
    };
    let rebound = fixture
        .provider_sessions
        .rebind_for_run(
            &next,
            authorization,
            AiProviderSessionBindRequest::new(
                changed_descriptor,
                AiProviderSessionCursor::new("retained.thread", "replacement-thread")
                    .expect("replacement cursor should validate"),
                "f".repeat(64),
                None,
            )
            .expect("replacement bind request should validate"),
        )
        .await
        .expect("the current plan should bind after old-provider absence");
    let opened = fixture
        .provider_sessions
        .open_for_run(&next, &rebound)
        .await
        .expect("replacement cursor should open under the same run fence");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "replacement-thread"
    );
}

#[tokio::test]
async fn provider_session_resume_atomically_rotates_a_fresh_current_principal() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let first = active_run(&fixture, &owner, "principal-rotation-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let first_claim = fixture
        .provider_sessions
        .bind_for_run(
            &first,
            AiProviderSessionBindRequest::new(
                descriptor.clone(),
                AiProviderSessionCursor::new("codex.thread", "principal-rotation-thread")
                    .expect("cursor should validate"),
                "c".repeat(64),
                Some(fixture.clock.now() + Duration::hours(1)),
            )
            .expect("bind request should validate"),
        )
        .await
        .expect("initial principal should bind the empty provider session");
    fixture
        .cancellation
        .request_cancellation(
            &owner,
            CancelAiRunInput {
                session_id: first.session_id().0,
                run_id: first.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner cancellation should become durable");
    let active = fixture
        .provider_sessions
        .settle_interrupted_turn(&first, AiRunInterruptSettlement::Settled)
        .await
        .expect("settled empty turn should release the retained provider session");
    assert_eq!(active.state(), AiProviderSessionState::Active);

    let refreshed_owner = principal(owner.subject());
    assert_ne!(owner.reference(), refreshed_owner.reference());
    fixture
        .principals
        .write()
        .expect("principal test store should be available")
        .insert(owner.subject().to_owned(), refreshed_owner.clone());
    let next = next_active_run(&fixture, &refreshed_owner, first.session_id()).await;

    fixture.access_allowed.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture
            .provider_sessions
            .claim_for_run(&next, &descriptor, active.transcript_fingerprint())
            .await,
        Err(AiError::Forbidden)
    ));
    fixture.access_allowed.store(true, Ordering::SeqCst);

    let refreshed_claim = fixture
        .provider_sessions
        .claim_for_run(&next, &descriptor, active.transcript_fingerprint())
        .await
        .expect("freshly authorized owner reference should atomically claim the same thread");
    let opened = fixture
        .provider_sessions
        .open_for_run(&next, &refreshed_claim)
        .await
        .expect("rotated claim should open under the fresh run fence");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "principal-rotation-thread"
    );
    assert_ne!(first_claim.run_id(), refreshed_claim.run_id());
}

async fn cleanup_failure_fixture() -> (
    ProviderSessionFixture,
    AiRunLease,
    AiProviderSessionTurnPlan,
) {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let first_run = active_run(&fixture, &owner, "rebind-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let first_claim = fixture
        .provider_sessions
        .bind_for_run(
            &first_run,
            AiProviderSessionBindRequest::new(
                descriptor.clone(),
                AiProviderSessionCursor::new("codex.thread", "deleted-thread")
                    .expect("old cursor should validate"),
                "c".repeat(64),
                None,
            )
            .expect("old bind request should validate"),
        )
        .await
        .expect("old provider session should bind");
    fixture
        .provider_sessions
        .require_cleanup(&first_claim, "provider_turn_uncertain")
        .await
        .expect("uncertain provider turn should require cleanup");

    let plan = AiProviderSessionTurnPlan::new(descriptor, "d".repeat(64)).unwrap();
    (fixture, first_run, plan)
}

#[tokio::test]
async fn cleanup_failures_grow_backoff_and_exhaust_without_authorizing_rebind() {
    check_cleanup_budget(true, false, 60).await;
}

#[tokio::test]
async fn cleanup_failures_exhaust_without_authorizing_rebind() {
    check_cleanup_budget(false, false, 60).await;
}

#[tokio::test]
async fn expired_cleanup_leases_also_exhaust_the_attempt_budget() {
    check_cleanup_budget(false, true, 60).await;
}

#[tokio::test]
async fn cleanup_backoff_scales_the_requested_base_delay() {
    check_cleanup_budget(true, false, 180).await;
}

async fn check_cleanup_budget(check_growth: bool, abandon_claim: bool, base_seconds: i64) {
    let (fixture, first_run, plan) = cleanup_failure_fixture().await;
    for attempt in 0..=10 {
        let cleanup = fixture
            .provider_sessions
            .claim_cleanup("cleanup-worker")
            .await
            .unwrap()
            .expect("retry should become eligible");
        if abandon_claim {
            fixture.clock.advance_seconds(301);
        } else {
            fixture
                .provider_sessions
                .schedule_cleanup_retry(
                    &cleanup,
                    Duration::seconds(base_seconds),
                    "provider_delete_unavailable",
                )
                .await
                .unwrap();
            if attempt < 10 {
                // Check the exact exponential boundary, including its one-hour cap.
                let delay = (base_seconds * (1_i64 << attempt)).min(3600);
                if check_growth {
                    fixture.clock.advance_seconds(delay - 1);
                    assert!(
                        fixture
                            .provider_sessions
                            .claim_cleanup("cleanup-worker")
                            .await
                            .unwrap()
                            .is_none(),
                        "cleanup must honor the growing delay"
                    );
                    fixture.clock.advance_seconds(1);
                } else {
                    fixture.clock.advance_seconds(3600);
                }
            }
        }
    }
    fixture.clock.advance_seconds(86400);
    for _ in 0..2 {
        assert!(
            fixture
                .provider_sessions
                .claim_cleanup("cleanup-worker")
                .await
                .unwrap()
                .is_none(),
            "exhausted failures must stop provider calls"
        );
    }
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&first_run, &plan)
            .await
            .unwrap(),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupExhausted)
    ));
}

#[tokio::test]
async fn exact_absence_authorizes_one_fenced_rebind_with_a_fresh_cursor() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let first_run = active_run(&fixture, &owner, "rebind-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let first_claim = fixture
        .provider_sessions
        .bind_for_run(
            &first_run,
            AiProviderSessionBindRequest::new(
                descriptor.clone(),
                AiProviderSessionCursor::new("codex.thread", "deleted-thread")
                    .expect("old cursor should validate"),
                "c".repeat(64),
                None,
            )
            .expect("old bind request should validate"),
        )
        .await
        .expect("old provider session should bind");
    fixture
        .provider_sessions
        .require_cleanup(&first_claim, "provider_turn_uncertain")
        .await
        .expect("uncertain provider turn should require cleanup");

    let unavailable_plan = AiProviderSessionTurnPlan::new(descriptor.clone(), "d".repeat(64))
        .expect("later plan should validate");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&first_run, &unavailable_plan)
            .await
            .expect("cleanup disposition should resolve"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupRequired)
    ));

    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("provider-session-cleanup-worker")
        .await
        .expect("cleanup claim should succeed")
        .expect("uncertain binding should need deletion");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&first_run, &unavailable_plan)
            .await
            .expect("in-progress disposition should resolve"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupInProgress)
    ));
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("cleanup cursor should open");
    assert_eq!(
        deletion.cursor().expose_to_provider_adapter(),
        "deleted-thread",
    );
    fixture
        .provider_sessions
        .schedule_cleanup_retry(
            &cleanup,
            Duration::seconds(1),
            "provider_delete_unavailable",
        )
        .await
        .expect("failed provider deletion should retain the cleanup fence");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&first_run, &unavailable_plan)
            .await
            .expect("backoff disposition should resolve"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupBackoff)
    ));
    fixture.clock.advance_seconds(61);
    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("provider-session-cleanup-worker")
        .await
        .expect("cleanup retry claim should succeed")
        .expect("backoff expiry should permit cleanup, not rebind");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("retried cleanup cursor should open");
    assert_eq!(
        deletion.cursor().expose_to_provider_adapter(),
        "deleted-thread",
        "retry must delete the original cursor rather than authorize replacement",
    );
    let absence = AiProviderSessionAbsenceProof::for_request(&deletion, fixture.clock.now());
    fixture
        .provider_sessions
        .complete_cleanup(&cleanup, absence)
        .await
        .expect("exact provider absence should persist");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&first_run, &unavailable_plan)
            .await
            .expect("same-run deleted disposition should resolve"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::Deleted)
    ));

    fixture
        .runs
        .finish(
            &first_run,
            AiRunCompletion::new(
                AiRunState::RecoveryRequired,
                "provider_turn_uncertain",
                None,
                None,
            )
            .expect("recovery completion should validate"),
        )
        .await
        .expect("uncertain run should finish recovery-required");
    let second_run = next_active_run(&fixture, &owner, first_run.session_id()).await;
    let changed_descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::OpenAiCompatible,
        "replacement-profile",
        "replacement-model",
        "e".repeat(64),
        "replacement-protocol/v3",
        "f".repeat(64),
    )
    .expect("changed descriptor should validate");
    let changed_plan = AiProviderSessionTurnPlan::new(changed_descriptor.clone(), "d".repeat(64))
        .expect("changed plan should validate");
    let authorization = match fixture
        .provider_sessions
        .disposition_for_run(&second_run, &changed_plan)
        .await
        .expect("deleted binding should be classified")
    {
        AiProviderSessionRunDisposition::RebindAllowed(authorization) => *authorization,
        other => panic!("expected rebind authority, got {other:?}"),
    };
    let other = fixture.other.clone();
    let other_run = active_run(&fixture, &other, "rebind-other-workspace").await;
    assert!(matches!(
        fixture
            .provider_sessions
            .rebind_for_run(
                &other_run,
                authorization.clone(),
                AiProviderSessionBindRequest::new(
                    changed_descriptor.clone(),
                    AiProviderSessionCursor::new("replacement.thread", "swapped-owner-thread")
                        .expect("swapped cursor should validate"),
                    "d".repeat(64),
                    None,
                )
                .expect("swapped request should validate"),
            )
            .await,
        Err(AiError::Conflict | AiError::NotFound | AiError::ReauthorizationFailed)
    ));
    assert!(matches!(
        fixture
            .provider_sessions
            .rebind_for_run(
                &second_run,
                authorization.clone(),
                AiProviderSessionBindRequest::new(
                    changed_descriptor.clone(),
                    AiProviderSessionCursor::new("replacement.thread", "swapped-transcript-thread")
                        .expect("swapped cursor should validate"),
                    "e".repeat(64),
                    None,
                )
                .expect("swapped transcript request should validate"),
            )
            .await,
        Err(AiError::Conflict)
    ));
    let stale_authorization = authorization.clone();
    let request = || {
        AiProviderSessionBindRequest::new(
            changed_descriptor.clone(),
            AiProviderSessionCursor::new("replacement.thread", "fresh-thread")
                .expect("fresh cursor should validate"),
            "d".repeat(64),
            None,
        )
        .expect("fresh bind request should validate")
    };
    let (first, second) = tokio::join!(
        fixture
            .provider_sessions
            .rebind_for_run(&second_run, authorization, request()),
        fixture
            .provider_sessions
            .rebind_for_run(&second_run, stale_authorization, request())
    );
    let rebound = match (first, second) {
        (Ok(claim), Err(AiError::Conflict)) | (Err(AiError::Conflict), Ok(claim)) => claim,
        outcomes => panic!("exactly one rebind should win: {outcomes:?}"),
    };
    assert_eq!(rebound.descriptor(), &changed_descriptor);
    let opened = fixture
        .provider_sessions
        .open_for_run(&second_run, &rebound)
        .await
        .expect("rebound cursor should open under its exact fence");
    assert_eq!(opened.cursor().expose_to_provider_adapter(), "fresh-thread");
    assert_ne!(
        opened.cursor().expose_to_provider_adapter(),
        "deleted-thread"
    );
}

/// Work item 4.2: every retained-thread invalidation must be disclosed on the
/// ordinary sequenced session stream, so a host can tell the user the model's
/// context was reset even though the durable transcript reads as continuous.
#[tokio::test]
async fn provider_session_invalidation_is_disclosed_on_the_session_stream() {
    let fixture = provider_session_fixture().await;
    let run = active_run(&fixture, &fixture.owner, "workspace-disclosure").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    let claim = fixture
        .provider_sessions
        .bind_for_run(
            &run,
            AiProviderSessionBindRequest::new(
                descriptor,
                AiProviderSessionCursor::new("codex.thread", "retained-thread")
                    .expect("cursor should validate"),
                "c".repeat(64),
                None,
            )
            .expect("bind request should validate"),
        )
        .await
        .expect("provider session should bind");

    let before = fixture
        .sessions
        .session_event_page(&fixture.owner, run.session_id(), 0, 500)
        .await
        .expect("events should replay");
    assert!(
        !before
            .events
            .iter()
            .any(|event| event.event_type == "provider_session_reset"),
        "binding alone must not disclose a reset"
    );

    // Pressing Stop after a completed turn is ordinary user behaviour, and it
    // currently costs the retained thread. That must be visible.
    fixture
        .provider_sessions
        .require_cleanup(&claim, "provider_session_cancelled_after_turn")
        .await
        .expect("invalidation should record cleanup");

    let after = fixture
        .sessions
        .session_event_page(&fixture.owner, run.session_id(), 0, 500)
        .await
        .expect("events should replay");
    let disclosure = after
        .events
        .iter()
        .find(|event| event.event_type == "provider_session_reset")
        .expect("invalidation must be disclosed");
    assert_eq!(
        disclosure.payload.0["reason"],
        serde_json::json!("provider_session_cancelled_after_turn")
    );
    assert_eq!(
        disclosure.payload.0.as_object().map(serde_json::Map::len),
        Some(2),
        "the disclosure carries only its tagged format and reason class"
    );
    assert!(disclosure.sequence > 0);
    assert_eq!(after.watermark, disclosure.sequence);

    // It participates in ordinary replay: a client resuming from the previous
    // watermark receives exactly this event.
    let resumed = fixture
        .sessions
        .session_event_page(&fixture.owner, run.session_id(), before.watermark, 500)
        .await
        .expect("replay from the earlier watermark should succeed");
    assert!(!resumed.reset_required);
    assert!(
        resumed
            .events
            .iter()
            .any(|event| event.event_type == "provider_session_reset")
    );
}

// Use real catalogue descriptor fingerprints, rather than substituting unrelated
// hashes at the rebind gate. The ORM session/run services own the full lifecycle;
// provider absence is supplied by the fixture, without a real peer or credentials.
fn catalogue(tools: &[(&str, &str)]) -> AiToolCatalog {
    let mut catalog = AiToolCatalog::new();
    for (id, argument_type) in tools {
        let disclosure = AiDisclosureSchema::new(
            "records-v1",
            AiDisclosureShape::object(
                AiDisclosureRule::exportable(DataClassification::Internal),
                [(
                    "records".to_owned(),
                    AiDisclosureShape::list(
                        AiDisclosureRule::exportable(DataClassification::Internal),
                        100,
                        AiDisclosureShape::object(
                            AiDisclosureRule::exportable(DataClassification::Internal),
                            [(
                                "id".to_owned(),
                                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                                    DataClassification::Internal,
                                )),
                            )],
                        ),
                    ),
                )],
            ),
        )
        .unwrap();
        let document = if *argument_type == "integer" {
            "query Search($term: Int!) { records(term: $term) { id } }"
        } else {
            "query Search($term: String!) { records(term: $term) { id } }"
        };
        let term_type = if *argument_type == "integer" {
            "Int"
        } else {
            "String"
        };
        let sdl = format!(
            "type Query {{ records(term: {term_type}!): [Record!]! }} type Record {{ id: ID! }}"
        );
        let contract = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("application").unwrap(),
            finished_schema_fingerprint(&sdl),
            "Search",
            document,
            "records-v1",
            disclosure.fingerprint().to_owned(),
        )
        .unwrap();
        let tool = AiToolDescriptor::new(
            *id,
            "Search readable records",
            AiToolOperationKind::Query,
            document,
            serde_json::json!({
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object", "properties": {"term": {"type": argument_type}},
                "required": ["term"], "additionalProperties": false
            }),
        )
        .unwrap()
        .with_result_projection("records-v1")
        .with_graphql_contract(contract);
        catalog
            .register_with_disclosure(&sdl, tool, disclosure)
            .unwrap();
    }
    catalog
}

fn catalogue_descriptor(catalog: &AiToolCatalog) -> AiProviderSessionDescriptor {
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::EagerExact,
        "a".repeat(64),
        catalog
            .descriptors()
            .map(|tool| tool.fingerprint.clone())
            .collect(),
        "fixture-projection/v1",
        "reviewed-model",
        ModelReasoningEffort::Unspecified,
        "b".repeat(64),
    )
    .unwrap();
    AiProviderSessionDescriptor::new_with_capability_binding(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "retained-runtime/v2",
        "c".repeat(64),
        &binding,
    )
    .unwrap()
}

#[tokio::test]
async fn retained_session_survives_added_tool() {
    catalogue_change_round_trip("add").await;
}
#[tokio::test]
async fn retained_session_survives_removed_tool() {
    catalogue_change_round_trip("remove").await;
}
#[tokio::test]
async fn retained_session_survives_changed_tool_schema() {
    catalogue_change_round_trip("schema").await;
}
#[tokio::test]
async fn retained_session_survives_unrelated_tool_change() {
    catalogue_change_round_trip("unrelated").await;
}

async fn catalogue_change_round_trip(case: &str) {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let first = active_run(&fixture, &owner, "changed-plan-workspace").await;
    let original = catalogue(&[("records.search", "string"), ("records.unused", "string")]);
    let changed = match case {
        "add" => catalogue(&[
            ("records.search", "string"),
            ("records.unused", "string"),
            ("records.added", "string"),
        ]),
        "remove" => catalogue(&[("records.unused", "string")]),
        "schema" => catalogue(&[("records.search", "integer"), ("records.unused", "string")]),
        "unrelated" => catalogue(&[("records.search", "string"), ("records.unused", "integer")]),
        _ => unreachable!(),
    };
    let original_descriptor = catalogue_descriptor(&original);
    let changed_descriptor = catalogue_descriptor(&changed);
    assert_ne!(original_descriptor, changed_descriptor);
    let mut policy = AiToolPolicySet::new(ToolMaturity::ReadOnly);
    for tool in original.descriptors() {
        policy.bind(AiToolPolicyBinding {
            tool_id: tool.id.clone(),
            fingerprint: tool.fingerprint.clone(),
            enabled: true,
        });
    }
    let added = AiToolId::parse("records.added").unwrap();
    if let Some(tool) = changed.descriptor(&added) {
        assert!(
            !policy.allows(tool),
            "registration must not enable an added tool"
        );
    }
    let used = AiToolId::parse("records.search").unwrap();
    if case == "remove" {
        assert!(matches!(
            changed.read_only_model_definition(&used, "records_search"),
            Err(AiError::Forbidden)
        ));
    }
    if case == "schema" {
        assert!(
            !policy.allows(changed.descriptor(&used).unwrap()),
            "stale policy must not grant changed arguments"
        );
    }
    if case == "unrelated" {
        assert!(policy.allows(changed.descriptor(&used).unwrap()));
    }
    fixture
        .provider_sessions
        .bind_for_run(
            &first,
            AiProviderSessionBindRequest::new(
                original_descriptor,
                AiProviderSessionCursor::new("retained.thread", "original-thread")
                    .expect("original cursor should validate"),
                "c".repeat(64),
                None,
            )
            .expect("original bind request should validate"),
        )
        .await
        .expect("original retained thread should bind");
    fixture
        .cancellation
        .request_cancellation(
            &owner,
            CancelAiRunInput {
                session_id: first.session_id().0,
                run_id: first.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner cancellation should become durable");
    let settled = fixture
        .provider_sessions
        .settle_interrupted_turn(&first, AiRunInterruptSettlement::Settled)
        .await
        .expect("settled empty turn should release the original thread");

    let next = next_active_run(&fixture, &owner, first.session_id()).await;
    let transcript = settled.transcript_fingerprint();
    let unchanged_plan =
        AiProviderSessionTurnPlan::new(catalogue_descriptor(&original), transcript).unwrap();
    assert!(
        matches!(
            fixture
                .provider_sessions
                .disposition_for_run(&next, &unchanged_plan)
                .await
                .unwrap(),
            AiProviderSessionRunDisposition::Resume(_)
        ),
        "the same transcript and catalogue must resume without cleanup"
    );
    let changed_plan = AiProviderSessionTurnPlan::new(changed_descriptor.clone(), transcript)
        .expect("changed plan should validate");
    assert!(matches!(
        fixture
            .provider_sessions
            .disposition_for_run(&next, &changed_plan)
            .await
            .expect("changed active plan should converge into cleanup"),
        AiProviderSessionRunDisposition::Unavailable(AiProviderSessionState::CleanupRequired)
    ));

    assert!(matches!(
        fixture
            .provider_sessions
            .claim_for_run(&next, &changed_descriptor, transcript)
            .await,
        Err(AiError::Conflict)
    ));

    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("changed-plan-cleanup-worker")
        .await
        .expect("cleanup claim should succeed")
        .expect("changed active plan should require deletion");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("old cursor should open only for deletion");
    assert_eq!(
        deletion.cursor().expose_to_provider_adapter(),
        "original-thread"
    );
    fixture
        .provider_sessions
        .schedule_cleanup_retry(
            &cleanup,
            Duration::seconds(1),
            "provider_delete_unavailable",
        )
        .await
        .expect("transient deletion failure should retain the cleanup origin");
    fixture.clock.advance_seconds(61);
    let cleanup = fixture
        .provider_sessions
        .claim_cleanup("changed-plan-cleanup-worker")
        .await
        .expect("cleanup retry claim should succeed")
        .expect("backoff expiry should expose the same deletion");
    let deletion = fixture
        .provider_sessions
        .open_for_cleanup(&cleanup, &protection_policy(cleanup.scope().clone()))
        .await
        .expect("retried cleanup cursor should open");
    fixture
        .provider_sessions
        .complete_cleanup(
            &cleanup,
            AiProviderSessionAbsenceProof::for_request(&deletion, fixture.clock.now()),
        )
        .await
        .expect("exact absence should tombstone the old cursor");

    let authorization = match fixture
        .provider_sessions
        .disposition_for_run(&next, &changed_plan)
        .await
        .expect("the same pre-dispatch run should receive rebind authority")
    {
        AiProviderSessionRunDisposition::RebindAllowed(authorization) => *authorization,
        other => panic!("expected same-run rebind authority, got {other:?}"),
    };
    let stale_request = AiProviderSessionBindRequest::new(
        catalogue_descriptor(&original),
        AiProviderSessionCursor::new("retained.thread", "stale-thread").unwrap(),
        transcript,
        None,
    )
    .unwrap();
    assert!(
        matches!(
            fixture
                .provider_sessions
                .rebind_for_run(&next, authorization.clone(), stale_request)
                .await,
            Err(AiError::Conflict)
        ),
        "new authorization must reject the old descriptor"
    );
    let rebound = fixture
        .provider_sessions
        .rebind_for_run(
            &next,
            authorization,
            AiProviderSessionBindRequest::new(
                changed_descriptor,
                AiProviderSessionCursor::new("retained.thread", "replacement-thread")
                    .expect("replacement cursor should validate"),
                transcript,
                None,
            )
            .expect("replacement bind request should validate"),
        )
        .await
        .expect("the current plan should bind after old-provider absence");
    let opened = fixture
        .provider_sessions
        .open_for_run(&next, &rebound)
        .await
        .expect("replacement cursor should open under the same run fence");
    assert_eq!(
        opened.cursor().expose_to_provider_adapter(),
        "replacement-thread"
    );
    let history = fixture
        .sessions
        .conversation_bootstrap(&owner, first.session_id(), 20, 20, 20)
        .await
        .unwrap();
    assert_eq!(
        history.messages.len(),
        2,
        "both user messages survive provider replacement"
    );
    assert!(!history.reset_required);
    let blocks = fixture
        .sessions
        .message_blocks(&owner, first.input_message_id(), None, 20)
        .await
        .unwrap();
    assert!(
        blocks.iter().any(|block| block
            .content
            .0
            .to_string()
            .contains("Start a retained provider turn")),
        "original durable text remains readable"
    );
}

/// Closes a test store's epoch through the public restore closure.
async fn close_store_epoch(database: &Database<SqliteBackend>) {
    let recovery =
        OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(agql_auth::SystemClock));
    recovery
        .reconcile_restore(
            &OrmAiRestoreFactCollector::new(database.clone()),
            "closed-epoch-test",
            None,
        )
        .await
        .expect("restore closure should record a closed epoch");
    assert!(matches!(
        recovery.readiness_proof().await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn interrupted_turn_settlement_refuses_a_closed_epoch() {
    let fixture = provider_session_fixture().await;
    let owner = fixture.owner.clone();
    let interrupted = active_run(&fixture, &owner, "closed-epoch-workspace").await;
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        "reviewed-local-profile",
        "reviewed-model",
        "a".repeat(64),
        "codex-app-server/v2",
        "b".repeat(64),
    )
    .expect("provider descriptor should validate");
    fixture
        .provider_sessions
        .bind_for_run(
            &interrupted,
            AiProviderSessionBindRequest::new(
                descriptor,
                AiProviderSessionCursor::new("codex.thread", "closed-epoch-thread")
                    .expect("cursor should validate"),
                "c".repeat(64),
                Some(fixture.clock.now() + Duration::hours(1)),
            )
            .expect("bind request should validate"),
        )
        .await
        .expect("empty provider thread should bind to the interrupted run");
    fixture
        .cancellation
        .request_cancellation(
            &owner,
            CancelAiRunInput {
                session_id: interrupted.session_id().0,
                run_id: interrupted.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("owner cancellation should become durable");

    close_store_epoch(fixture.sessions.database()).await;
    assert!(matches!(
        fixture
            .provider_sessions
            .settle_interrupted_turn(&interrupted, AiRunInterruptSettlement::Settled)
            .await,
        Err(AiError::RuntimeNotReady)
    ));
}
