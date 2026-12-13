//! Phase 2 usage sub-channels, IANA-timezone rollups, external ingestion,
//! GraphQL control-plane root, and 0.88.0 -> 0.90.0 backup/restore tests
//! (#1055, ADR-0016).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, FixedClock, MfaAcceptance,
    RecentMfaPolicy, ResolvedPrincipal, SessionAssurance, SessionContext, SystemClock,
};
use async_graphql::{EmptyMutation, EmptySubscription, Request, Schema};
use async_trait::async_trait;
use graphql_orm::db::{ConnectionOptions, Database};
use graphql_orm::graphql::orm::{
    ApplyOptions, GraphqlOrmBackupRuntime, MigrationRisk, OrmSchemaModule, RestoreContext,
    SchemaModuleCatalog,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::SqliteBackend;
use graphql_orm_ai::*;
use time::{Date, Duration, Month, OffsetDateTime};
use uuid::Uuid;

struct FixedUsageAccess(AiUsageReadAccess);

#[async_trait]
impl AiUsageAccessPolicy for FixedUsageAccess {
    async fn read_access(&self, _principal: &AuthPrincipal, _scope: &AiScope) -> AiUsageReadAccess {
        self.0
    }
}

struct AllowAllAiAccess;

#[async_trait]
impl AiAccessPolicy for AllowAllAiAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("usage-test-allow", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("usage-test-allow", "v1")
    }
}

struct AllowAllConfig;

#[async_trait]
impl AiConfigurationAccessPolicy for AllowAllConfig {
    async fn can_configure(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiConfigurationAction,
    ) -> bool {
        true
    }
}

struct AllowAllProtection;

#[async_trait]
impl AiContentProtectionPolicyResolver for AllowAllProtection {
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

struct TestHarnessDiscovery {
    harnesses: Mutex<Vec<AiInstalledHarnessView>>,
}

impl TestHarnessDiscovery {
    fn new(harnesses: Vec<AiInstalledHarnessView>) -> Arc<Self> {
        Arc::new(Self {
            harnesses: Mutex::new(harnesses),
        })
    }

    fn set_usage_access_state(&self, instance_id: &str, access: AiHarnessUsageAccess) {
        let mut guard = self.harnesses.lock().unwrap();
        for harness in guard.iter_mut() {
            if harness.instance_id == instance_id {
                harness.usage_access = access;
            }
        }
    }

    fn set_enabled(&self, instance_id: &str, enabled: bool) {
        let mut guard = self.harnesses.lock().unwrap();
        for harness in guard.iter_mut() {
            if harness.instance_id == instance_id {
                harness.enabled = enabled;
            }
        }
    }
}

#[async_trait]
impl AiHarnessDiscoveryService for TestHarnessDiscovery {
    async fn list_harnesses(
        &self,
        _principal: &AuthPrincipal,
        _scope: AiScope,
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        Ok(self.harnesses.lock().unwrap().clone())
    }
}

fn harness_view(
    instance_id: &str,
    driver_kind: &str,
    enabled: bool,
    usage_access: AiHarnessUsageAccess,
) -> AiInstalledHarnessView {
    AiInstalledHarnessView {
        instance_id: instance_id.to_owned(),
        driver_kind: driver_kind.to_owned(),
        display_name: format!("Test {instance_id}"),
        enabled,
        installed: true,
        observed_version: Some("1.0.0".to_owned()),
        readiness: if enabled {
            AiHarnessReadiness::Ready
        } else {
            AiHarnessReadiness::Disabled
        },
        usage_access,
        capabilities: AiHarnessCapabilitiesView::default(),
    }
}

fn utc_ts(year: i32, month: Month, day: u8, hour: u8, minute: u8, second: u8) -> i64 {
    Date::from_calendar_date(year, month, day)
        .unwrap()
        .with_hms(hour, minute, second)
        .unwrap()
        .assume_utc()
        .unix_timestamp()
}

async fn setup_db() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    migrate(database).await
}

async fn migrate(database: Database<SqliteBackend>) -> Database<SqliteBackend> {
    let module = AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities("ai-090-test", "AI 0.90.0 test", module.entities())
        .await
        .expect("0.90.0 schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("0.90.0 schema should apply");
    open_test_epoch(&database).await;
    database
}

async fn open_test_epoch(database: &Database<SqliteBackend>) {
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(SystemClock))
        .readiness_proof()
        .await
        .expect("test runtime epoch should open");
}

fn mfa_policy() -> RecentMfaPolicy {
    RecentMfaPolicy {
        maximum_age: Duration::minutes(15),
        clock_skew: Duration::seconds(30),
        allowed_amr: vec!["otp".to_owned()],
        allowed_acr: vec!["urn:test:loa:2".to_owned()],
        required_amr: Vec::new(),
        required_context: None,
        match_mode: AssuranceMatchMode::All,
    }
}

fn user_principal(subject: &str, tenant_id: &str, now: OffsetDateTime) -> AuthPrincipal {
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:test:loa:2".to_owned()),
        Some("test".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("valid assurance");
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_roles(vec!["admin".to_owned()])
            .with_session(SessionContext::default().with_assurance(assurance))
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                auth_time: Some(now.unix_timestamp()),
                amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                acr: Some("urn:test:loa:2".to_owned()),
                tenant_id: Some(tenant_id.to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

fn resolved(principal: AuthPrincipal, now: OffsetDateTime) -> ResolvedPrincipal {
    ResolvedPrincipal::new(principal.reference(), principal, now)
        .expect("resolved principal should validate")
}

struct SeededReservation {
    session_id: AiSessionId,
    budget: OrmAiBudgetService,
    res_principal: ResolvedPrincipal,
    reconciliation: AiBudgetReconciliation,
}

#[allow(clippy::too_many_arguments)]
async fn reserve_for_usage_test(
    database: &Database<SqliteBackend>,
    principal: &AuthPrincipal,
    scope: &AiScope,
    now: OffsetDateTime,
    pricing_version: &str,
    provider_kind: ProviderKind,
    model: &str,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
    cost_microunits: u64,
    existing_session: Option<AiSessionId>,
) -> SeededReservation {
    let clock = Arc::new(FixedClock::new(now));
    let budget_policy_limits = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 100_000_000,
            output_tokens: 100_000_000,
            tool_units: 1_000,
            image_units: 1_000,
            cost_microunits: 100_000_000,
            runs: 1_000,
        },
        4,
    )
    .expect("budget policy limits should validate");
    let provisioner = OrmAiBudgetPolicyProvisioner::new(
        database.clone(),
        AiDeploymentActor::new("usage-test").expect("actor should validate"),
        budget_policy_limits,
    );
    provisioner
        .ensure_budget_policy(AiDeploymentBudgetPolicy {
            scope: scope.clone(),
            principal_kind: None,
            principal_subject: None,
            interval: AiBudgetIntervalInput::Day,
            maximum_input_tokens: Some(100_000_000),
            maximum_output_tokens: Some(100_000_000),
            maximum_tool_units: Some(1_000),
            maximum_image_units: Some(1_000),
            maximum_cost_microunits: Some(100_000_000),
            maximum_runs: Some(1_000),
            enabled: true,
        })
        .await
        .expect("budget policy should provision");

    let sessions = OrmAiSessionService::new(
        database.clone(),
        Arc::new(AllowAllAiAccess),
        Arc::new(AllowAllProtection),
        Arc::new(DatabaseManagedContentProtector),
    )
    .with_clock(clock.clone());
    let session_id = match existing_session {
        Some(id) => id,
        None => {
            let created = sessions
                .create_session(
                    principal,
                    CreateAiSessionInput {
                        execution_selection: None,
                        scope: AiScopeInput {
                            kind: scope.kind.clone(),
                            id: scope.id.clone(),
                            tenant_id: scope.tenant_id.clone(),
                        },
                        title: Some("usage test session".to_owned()),
                    },
                )
                .await
                .expect("session should create");
            AiSessionId(created.id)
        }
    };

    sessions
        .send_message(
            principal,
            SendAiMessageInput {
                session_id: session_id.0,
                text: "test turn".to_owned(),
                attachment_ids: vec![],
                client_message_id: Uuid::new_v4(),
                references: vec![],
            },
        )
        .await
        .expect("message should enqueue run");

    let runs = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        AiRunServiceLimits::new(Duration::minutes(1), Duration::minutes(1), 16, 3, 3)
            .expect("run limits should validate"),
    );
    let lease = runs
        .claim_next("usage-test-worker")
        .await
        .expect("run should claim")
        .expect("claim should succeed");
    let running = runs.start(&lease).await.expect("run should start");

    let budget = OrmAiBudgetService::new(
        database.clone(),
        clock,
        AiBudgetServiceLimits::new(
            AiBudgetAmounts {
                input_tokens: 100_000_000,
                output_tokens: 100_000_000,
                tool_units: 1_000,
                image_units: 1_000,
                cost_microunits: 100_000_000,
                runs: 10,
            },
            Duration::minutes(10),
            Duration::minutes(10),
            8,
            4,
        )
        .expect("budget limits should validate"),
    );
    let res_principal = resolved(principal.clone(), now);
    let reservation = budget
        .reserve(
            &res_principal,
            AiBudgetReservationRequest {
                scope: scope.clone(),
                session_id,
                run_id: running.run_id(),
                attempt_id: running.attempt_id(),
                lease_generation: running.lease_generation(),
                provider_kind,
                model: model.to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified,
                pricing_policy_version: pricing_version.to_owned(),
                estimate: AiBudgetAmounts {
                    input_tokens: input_tokens + 100,
                    output_tokens: output_tokens + 100,
                    tool_units: 1,
                    image_units: 0,
                    cost_microunits: cost_microunits + 1_000,
                    runs: 1,
                },
                idempotency_key: format!("idem-{}", Uuid::new_v4()),
                expires_at: now + Duration::seconds(30),
            },
        )
        .await
        .expect("reservation should succeed");

    let reconciliation = AiBudgetReconciliation {
        reservation_id: reservation.id(),
        attempt_id: running.attempt_id(),
        lease_generation: running.lease_generation(),
        actual: Some(AiBudgetAmounts {
            input_tokens,
            output_tokens,
            tool_units: 1,
            image_units: 0,
            cost_microunits,
            runs: 1,
        }),
        cached_input_tokens: Some(cached_input_tokens),
        outcome: AiBudgetReconciliationOutcome::Commit,
    };

    SeededReservation {
        session_id,
        budget,
        res_principal,
        reconciliation,
    }
}

#[allow(clippy::too_many_arguments)]
async fn seed_orm_budget_commit(
    database: &Database<SqliteBackend>,
    principal: &AuthPrincipal,
    scope: &AiScope,
    now: OffsetDateTime,
    pricing_version: &str,
    provider_kind: ProviderKind,
    model: &str,
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
    reasoning_output_tokens: u64,
    cost_microunits: u64,
    harness_kind: Option<AiHarnessDriverKind>,
    provider_instance_id: Option<AiHarnessInstanceId>,
    existing_session: Option<AiSessionId>,
) -> SeededReservation {
    let seeded = reserve_for_usage_test(
        database,
        principal,
        scope,
        now,
        pricing_version,
        provider_kind,
        model,
        input_tokens,
        cached_input_tokens,
        output_tokens,
        cost_microunits,
        existing_session,
    )
    .await;

    let mut details = AiUsageRecordingDetails::new()
        .with_cache_write_input_tokens(cache_write_input_tokens)
        .with_reasoning_output_tokens(reasoning_output_tokens);
    if let Some(kind) = harness_kind {
        details = details.with_harness_kind(kind);
    }
    if let Some(instance) = provider_instance_id {
        details = details.with_provider_instance_id(instance);
    }

    seeded
        .budget
        .reconcile_with_usage_details(
            &seeded.res_principal,
            seeded.reconciliation.clone(),
            details,
        )
        .await
        .expect("reconcile_with_usage_details should succeed");

    seeded
}

#[tokio::test]
async fn orm_reconcile_records_five_channels_auto_cache_savings_and_pricing_breakdown() {
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let clock = Arc::new(FixedClock::new(now));
    let alice = user_principal("alice", "tenant-1", now);
    let scope = AiScope::new("tenant", "workspace-1").with_tenant_id("tenant-1");

    let pricing = OrmAiPricingService::new(
        database.clone(),
        Arc::new(AllowAllConfig),
        mfa_policy(),
        clock,
        AiPricingCatalogManagementLimits::new(1_000_000, 100_000_000, 10)
            .unwrap()
            .with_maximum_builtin_tool_microunits_per_call(1_000_000),
    );
    let policy = pricing
        .create_pricing_policy(
            &alice,
            CreateAiPricingPolicyInput {
                scope: AiScopeInput {
                    kind: scope.kind.clone(),
                    id: scope.id.clone(),
                    tenant_id: scope.tenant_id.clone(),
                },
                provider_kind: AiProviderKindInput::Anthropic,
                provider_model: "claude-sonnet-4-6".to_owned(),
                fixed_call_microunits: 100,
                input_microunits_per_million: 3_000_000,
                cached_input_microunits_per_million: 300_000,
                output_microunits_per_million: 15_000_000,
                web_search_microunits_per_call: 500,
                file_search_microunits_per_call: 0,
            },
        )
        .await
        .expect("pricing policy should create");

    // Verify pure per-category cost breakdown and cache savings helper:
    // 1,000,000 total input (500,000 cached, 500,000 uncached) + 100,000 output + 1 web search
    let breakdown = policy
        .estimate_cost_breakdown(1_000_000, 500_000, 100_000, 1, 0)
        .expect("cost breakdown should compute");
    assert_eq!(breakdown.fixed_call_microunits, 100);
    assert_eq!(breakdown.uncached_input_microunits, 1_500_000);
    assert_eq!(breakdown.cached_input_microunits, 150_000);
    assert_eq!(breakdown.output_microunits, 1_500_000);
    assert_eq!(breakdown.web_search_microunits, 500);
    assert_eq!(breakdown.total_cost_microunits, 3_150_600);
    // Saving on 500,000 cached tokens: 1,500,000 - 150,000 = 1,350,000 microunits.
    assert_eq!(breakdown.cache_savings_microunits, 1_350_000);

    // Commit ORM usage with 5-channel sub-channels and let OrmAiBudgetService derive cache savings.
    // Total input = 1,000,000 (500,000 cached + 100,000 cache_write + 400,000 uncached).
    // Total output = 100,000 (30,000 reasoning + 70,000 standard output).
    let seeded = seed_orm_budget_commit(
        &database,
        &alice,
        &scope,
        now,
        &policy.version_reference,
        ProviderKind::Anthropic,
        "claude-sonnet-4-6",
        1_000_000,
        500_000,
        100_000,
        100_000,
        30_000,
        3_150_600,
        Some(AiHarnessDriverKind::claude_code()),
        Some(AiHarnessInstanceId::new("claude-work").unwrap()),
        None,
    )
    .await;

    // m2: Identical reconcile_with_usage_details replay succeeds idempotently.
    let same_details = AiUsageRecordingDetails::new()
        .with_cache_write_input_tokens(100_000)
        .with_reasoning_output_tokens(30_000)
        .with_harness_kind(AiHarnessDriverKind::claude_code())
        .with_provider_instance_id(AiHarnessInstanceId::new("claude-work").unwrap());
    seeded
        .budget
        .reconcile_with_usage_details(
            &seeded.res_principal,
            seeded.reconciliation.clone(),
            same_details,
        )
        .await
        .expect("identical replay of reconcile_with_usage_details must be idempotent");

    // m2: Conflicting non-default details on replay fail closed with Conflict.
    let conflicting_details = AiUsageRecordingDetails::new()
        .with_cache_write_input_tokens(100_000)
        .with_reasoning_output_tokens(45_000)
        .with_harness_kind(AiHarnessDriverKind::claude_code())
        .with_provider_instance_id(AiHarnessInstanceId::new("claude-work").unwrap());
    let conflict = seeded
        .budget
        .reconcile_with_usage_details(
            &seeded.res_principal,
            seeded.reconciliation.clone(),
            conflicting_details,
        )
        .await
        .expect_err("conflicting sub-channel details on replay must return Conflict");
    assert!(matches!(conflict, AiError::Conflict));

    // m2: Default reconcile() replay remains backward-compatible and idempotent.
    seeded
        .budget
        .reconcile(&seeded.res_principal, seeded.reconciliation.clone())
        .await
        .expect("default reconcile() replay must remain idempotent");

    // Existing AiUsageView remains unchanged.
    let legacy_usage = OrmAiUsageService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let legacy_page = legacy_usage
        .usage(
            &alice,
            scope.clone(),
            AiUsageFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("legacy aiUsage should still work");
    assert_eq!(legacy_page.edges.len(), 1);
    assert_eq!(legacy_page.edges[0].node.input_tokens, 1_000_000);
    assert_eq!(legacy_page.edges[0].node.cached_input_tokens, 500_000);
    assert_eq!(legacy_page.edges[0].node.output_tokens, 100_000);

    // New AiUsageDetailView exposes all 5 disjoint channels + harness attribution + auto cache savings.
    let rollups = OrmAiUsageRollupService::new(
        database,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let details = rollups
        .usage_details(
            &alice,
            scope.clone(),
            AiUsageDetailFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("usage details should load");
    assert_eq!(details.edges.len(), 1);
    let node = &details.edges[0].node;
    assert_eq!(node.source, AiUsageRecordSource::Orm);
    assert_eq!(node.session_id, Some(seeded.session_id.0));
    assert_eq!(node.harness_kind.as_deref(), Some("claude_code"));
    assert_eq!(node.provider_instance_id.as_deref(), Some("claude-work"));
    assert_eq!(node.uncached_input_tokens, 400_000);
    assert_eq!(node.cached_input_tokens, 500_000);
    assert_eq!(node.cache_write_input_tokens, 100_000);
    assert_eq!(node.output_tokens, 70_000);
    assert_eq!(node.reasoning_output_tokens, 30_000);
    assert_eq!(node.total_tokens, 1_100_000);
    assert_eq!(node.cost_microunits, Some(3_150_600));
    assert_eq!(node.cache_savings_microunits, Some(1_350_000));
}

#[tokio::test]
async fn corrupt_pricing_policy_degrades_cache_savings_without_aborting_budget_commit() {
    // m1: Optional cache-savings derivation must never abort an authoritative budget commit.
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let scope = AiScope::new("tenant", "workspace-corrupt-price").with_tenant_id("tenant-1");

    // Seed a corrupt stored pricing policy row (negative rate fails validate_record).
    let version_ref = "pricing-corrupt-v1";
    graphql_orm::sqlx::query(
        "INSERT INTO graphql_orm_ai_pricing_policies \
         (id, version_reference, scope_key, scope_kind, scope_id, tenant_id, \
          provider_kind, provider_model, fixed_call_microunits, \
          input_microunits_per_million, cached_input_microunits_per_million, \
          output_microunits_per_million, web_search_microunits_per_call, \
          file_search_microunits_per_call, created_by_principal_kind, \
          created_by_subject, created_at) \
         VALUES (?, ?, ?, 'tenant', 'workspace-corrupt-price', 'tenant-1', \
                 'anthropic', 'claude-sonnet-4-6', 0, -500, 100, 1000, 0, 0, \
                 'user', 'alice', ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(version_ref)
    .bind(ai_scope_key(&scope))
    .bind(now.unix_timestamp())
    .execute(database.pool())
    .await
    .expect("corrupt pricing policy fixture should insert");

    let seeded = seed_orm_budget_commit(
        &database,
        &alice,
        &scope,
        now,
        version_ref,
        ProviderKind::Anthropic,
        "claude-sonnet-4-6",
        10_000,
        4_000,
        1_000,
        2_000,
        500,
        9_500,
        None,
        None,
        None,
    )
    .await;

    let rollups = OrmAiUsageRollupService::new(
        database,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let details = rollups
        .usage_details(
            &alice,
            scope,
            AiUsageDetailFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("usage details should load");
    assert_eq!(details.edges.len(), 1);
    let node = &details.edges[0].node;
    assert_eq!(node.session_id, Some(seeded.session_id.0));
    assert_eq!(node.cost_microunits, Some(9_500));
    assert_eq!(node.cache_savings_microunits, None);
    assert_eq!(node.uncached_input_tokens, 5_000);
    assert_eq!(node.cached_input_tokens, 4_000);
    assert_eq!(node.cache_write_input_tokens, 1_000);
    assert_eq!(node.output_tokens, 1_500);
    assert_eq!(node.reasoning_output_tokens, 500);
}

#[tokio::test]
async fn external_ingestion_enforces_server_verified_consent_idempotency_conflict_and_concurrency()
{
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let bob = user_principal("bob", "tenant-2", now);
    let scope_a = AiScope::new("tenant", "ws-a").with_tenant_id("tenant-1");
    let scope_b = AiScope::new("tenant", "ws-b").with_tenant_id("tenant-2");

    let discovery = TestHarnessDiscovery::new(vec![
        harness_view(
            "codex-personal",
            AiHarnessDriverKind::CODEX,
            true,
            AiHarnessUsageAccess::Unset,
        ),
        harness_view(
            "claude-unconsented",
            AiHarnessDriverKind::CLAUDE_CODE,
            true,
            AiHarnessUsageAccess::Denied,
        ),
    ]);
    let ingest = OrmAiExternalUsageIngestionService::new(database.clone(), discovery.clone());

    let sample = AiExternalUsageRecordInput::new(
        "sha256-same-key-0001",
        AiHarnessDriverKind::codex(),
        AiHarnessInstanceId::new("codex-personal").unwrap(),
        ProviderKind::LocalHarness,
        "rollout-sess-1",
        "gpt-5-codex",
        1_780_000_000,
    )
    .with_tokens(500, 300, 0, 120, 80);

    // M2: Unset and Denied server-side consent must fail closed.
    for access in [AiHarnessUsageAccess::Unset, AiHarnessUsageAccess::Denied] {
        discovery.set_usage_access_state("codex-personal", access);
        let err = ingest
            .ingest_external_usage(AiExternalUsageIngestionRequest::new(
                scope_a.clone(),
                alice.clone(),
                vec![sample.clone()],
            ))
            .await
            .expect_err("unconsented ingestion must be refused");
        assert!(matches!(err, AiError::Forbidden));
    }

    // M2: Unknown instance ID must fail closed.
    discovery.set_usage_access_state("codex-personal", AiHarnessUsageAccess::Allowed);
    let unknown_record = AiExternalUsageRecordInput::new(
        "sha256-unknown-inst",
        AiHarnessDriverKind::codex(),
        AiHarnessInstanceId::new("codex-nonexistent").unwrap(),
        ProviderKind::LocalHarness,
        "rollout-sess-u",
        "gpt-5-codex",
        1_780_000_000,
    )
    .with_tokens(10, 0, 0, 5, 0);
    let unknown_err = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![unknown_record],
        ))
        .await
        .expect_err("unknown harness instance must fail closed");
    assert!(matches!(unknown_err, AiError::Forbidden));

    // M2: Disabled instance must fail closed even when usage_access is Allowed.
    discovery.set_enabled("codex-personal", false);
    let disabled_err = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![sample.clone()],
        ))
        .await
        .expect_err("disabled harness instance must fail closed");
    assert!(matches!(disabled_err, AiError::Forbidden));
    discovery.set_enabled("codex-personal", true);

    // M2: harness_kind mismatch against instance's driver_kind must fail closed.
    let mismatched_kind = AiExternalUsageRecordInput::new(
        "sha256-kind-mismatch",
        AiHarnessDriverKind::claude_code(),
        AiHarnessInstanceId::new("codex-personal").unwrap(),
        ProviderKind::Anthropic,
        "rollout-sess-m",
        "claude-sonnet-4-6",
        1_780_000_000,
    )
    .with_tokens(10, 0, 0, 5, 0);
    let kind_err = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![mismatched_kind],
        ))
        .await
        .expect_err("driver_kind mismatch must fail closed");
    assert!(matches!(kind_err, AiError::Forbidden));

    // M2: Mixed batch (consented instance + unconsented instance) must refuse the
    // entire batch atomically and insert zero rows.
    let unconsented_claude = AiExternalUsageRecordInput::new(
        "sha256-smuggled-claude",
        AiHarnessDriverKind::claude_code(),
        AiHarnessInstanceId::new("claude-unconsented").unwrap(),
        ProviderKind::Anthropic,
        "claude-sess-smuggled",
        "claude-sonnet-4-6",
        1_780_000_000,
    )
    .with_tokens(50, 0, 0, 20, 0);
    let mixed_err = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![sample.clone(), unconsented_claude],
        ))
        .await
        .expect_err("mixed batch with unconsented instance must fail closed");
    assert!(matches!(mixed_err, AiError::Forbidden));
    let rollups = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let after_mixed = rollups
        .usage_details(
            &alice,
            scope_a.clone(),
            AiUsageDetailFilter::validate(
                AiUsageDetailFilterInput::new().with_source(AiUsageRecordSource::External),
            )
            .unwrap(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("details query should succeed");
    assert!(
        after_mixed.edges.is_empty(),
        "failed mixed-consent batch must insert zero rows"
    );

    // Cross-tenant owner principal mismatch must fail closed.
    let cross_tenant = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_b.clone(),
            alice.clone(),
            vec![sample.clone()],
        ))
        .await
        .expect_err("tenant mismatch must be refused");
    assert!(matches!(cross_tenant, AiError::Forbidden));

    // Allowed ingestion inserts once, and duplicate within the same batch is skipped idempotently.
    let first = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![sample.clone(), sample.clone()],
        ))
        .await
        .expect("consented ingestion should succeed");
    assert_eq!(first.inserted_count, 1);
    assert_eq!(first.duplicate_skipped_count, 1);

    // Replaying the exact same record is idempotent.
    let replay = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![sample.clone()],
        ))
        .await
        .expect("exact replay should be idempotent");
    assert_eq!(replay.inserted_count, 0);
    assert_eq!(replay.duplicate_skipped_count, 1);

    // Replaying the same dedupe_key with modified tokens in the same scope fails closed with Conflict.
    let mut tampered = sample.clone();
    tampered.output_tokens = 999;
    let conflict = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![tampered],
        ))
        .await
        .expect_err("conflicting replay must return Conflict");
    assert!(matches!(conflict, AiError::Conflict));

    // M2: Revoking consent after an earlier ingest immediately blocks subsequent ingests.
    discovery.set_usage_access_state("codex-personal", AiHarnessUsageAccess::Denied);
    let after_revoke = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a.clone(),
            alice.clone(),
            vec![sample.clone()],
        ))
        .await
        .expect_err("revoked consent must fail closed");
    assert!(matches!(after_revoke, AiError::Forbidden));
    discovery.set_usage_access_state("codex-personal", AiHarnessUsageAccess::Allowed);

    // m3: Concurrent duplicate ingestion with the same dedupe_key resolves idempotently
    // (one inserts, one skips; no raw DB error).
    let concurrent_record = AiExternalUsageRecordInput::new(
        "sha256-concurrent-key-0001",
        AiHarnessDriverKind::codex(),
        AiHarnessInstanceId::new("codex-personal").unwrap(),
        ProviderKind::LocalHarness,
        "rollout-sess-concurrent",
        "gpt-5-codex",
        1_780_000_010,
    )
    .with_tokens(200, 50, 0, 40, 10);
    let req1 = AiExternalUsageIngestionRequest::new(
        scope_a.clone(),
        alice.clone(),
        vec![concurrent_record.clone()],
    );
    let req2 = AiExternalUsageIngestionRequest::new(
        scope_a.clone(),
        alice.clone(),
        vec![concurrent_record],
    );
    let (res1, res2) = tokio::join!(
        ingest.ingest_external_usage(req1),
        ingest.ingest_external_usage(req2)
    );
    let out1 = res1.expect("first concurrent ingest should succeed");
    let out2 = res2.expect("second concurrent ingest should succeed idempotently");
    assert_eq!(out1.inserted_count + out2.inserted_count, 1);
    assert_eq!(
        out1.duplicate_skipped_count + out2.duplicate_skipped_count,
        1
    );

    // A different tenant/scope can independently use the same dedupe_key without collision or probing.
    let other_tenant = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_b,
            bob,
            vec![sample],
        ))
        .await
        .expect("different scope dedupe namespace must be isolated");
    assert_eq!(other_tenant.inserted_count, 1);
    assert_eq!(other_tenant.duplicate_skipped_count, 0);

    // Duplicate instance ID returned by discovery fails closed as InvalidConfiguration.
    let duplicate_discovery = TestHarnessDiscovery::new(vec![
        harness_view(
            "codex-dup",
            AiHarnessDriverKind::CODEX,
            true,
            AiHarnessUsageAccess::Allowed,
        ),
        harness_view(
            "codex-dup",
            AiHarnessDriverKind::CODEX,
            true,
            AiHarnessUsageAccess::Allowed,
        ),
    ]);
    let dup_ingest = OrmAiExternalUsageIngestionService::new(database, duplicate_discovery);
    let dup_err = dup_ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope_a,
            alice,
            vec![
                AiExternalUsageRecordInput::new(
                    "dup-inst-key",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-dup").unwrap(),
                    ProviderKind::LocalHarness,
                    "sess-dup",
                    "gpt-5-codex",
                    1_780_000_020,
                )
                .with_tokens(1, 0, 0, 1, 0),
            ],
        ))
        .await
        .expect_err("duplicate discovery instance must fail closed");
    assert!(matches!(dup_err, AiError::InvalidConfiguration(_)));
}

#[tokio::test]
async fn rollups_handle_dst_distinct_sessions_access_policies_and_scan_bounds() {
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let bob = user_principal("bob", "tenant-1", now);
    let mallory_other_tenant = user_principal("mallory", "tenant-2", now);
    let scope = AiScope::new("tenant", "ws-1").with_tenant_id("tenant-1");

    let discovery = TestHarnessDiscovery::new(vec![
        harness_view(
            "codex-a",
            AiHarnessDriverKind::CODEX,
            true,
            AiHarnessUsageAccess::Allowed,
        ),
        harness_view(
            "claude-b",
            AiHarnessDriverKind::CLAUDE_CODE,
            true,
            AiHarnessUsageAccess::Allowed,
        ),
    ]);
    let ingest = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);

    // 2026-11-01 America/New_York fall-back DST day (25 hours).
    // 05:15Z = 01:15 EDT (-04:00)
    // 06:15Z = 01:15 EST (-05:00)
    let ts_edt = utc_ts(2026, Month::November, 1, 5, 15, 0);
    let ts_est = utc_ts(2026, Month::November, 1, 6, 15, 0);
    let window_from = utc_ts(2026, Month::November, 1, 0, 0, 0);
    let window_to = utc_ts(2026, Month::November, 2, 12, 0, 0);

    // Alice has one external session ("sess-shared") spanning BOTH DST hours and TWO models.
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "k-1",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-a").unwrap(),
                    ProviderKind::LocalHarness,
                    "sess-shared",
                    "gpt-5-codex",
                    ts_edt,
                )
                .with_tokens(100, 50, 10, 40, 20)
                .with_cost_microunits(500)
                .with_cache_savings_microunits(120),
                AiExternalUsageRecordInput::new(
                    "k-2",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-a").unwrap(),
                    ProviderKind::LocalHarness,
                    "sess-shared",
                    "gpt-5-mini",
                    ts_est,
                )
                .with_tokens(200, 0, 0, 50, 0),
            ],
        ))
        .await
        .expect("alice external records should ingest");

    // Bob has a separate session in the first hour.
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            bob.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "k-3",
                    AiHarnessDriverKind::claude_code(),
                    AiHarnessInstanceId::new("claude-b").unwrap(),
                    ProviderKind::Anthropic,
                    "bob-sess",
                    "claude-sonnet-4-6",
                    ts_edt + 60,
                )
                .with_tokens(300, 100, 50, 80, 10)
                .with_cost_microunits(900)
                .with_cache_savings_microunits(300),
            ],
        ))
        .await
        .expect("bob external records should ingest");

    // Also seed ORM usage rows for both Alice and Bob (for OwnPrincipal details isolation).
    seed_orm_budget_commit(
        &database,
        &alice,
        &scope,
        now,
        "unpriced",
        ProviderKind::OpenAi,
        "gpt-5",
        100,
        20,
        5,
        40,
        10,
        500,
        None,
        None,
        None,
    )
    .await;
    seed_orm_budget_commit(
        &database,
        &bob,
        &scope,
        now,
        "unpriced",
        ProviderKind::OpenAi,
        "gpt-5",
        200,
        40,
        10,
        60,
        15,
        800,
        None,
        None,
        None,
    )
    .await;

    // 1. WholeScope hourly rollup in America/New_York separates 01:00-04:00 from 01:00-05:00
    //    and counts distinct_session_count = 2 (not 3 across buckets).
    let whole_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let hourly = whole_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(window_from, window_to)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("America/New_York")
                    .with_group_by(vec![
                        AiUsageRollupDimension::PrincipalSubject,
                        AiUsageRollupDimension::ProviderModel,
                    ])
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("hourly rollup should succeed");

    assert_eq!(hourly.timezone, "America/New_York");
    assert_eq!(hourly.distinct_session_count, 2);
    assert_eq!(hourly.totals.record_count, 3);
    assert_eq!(hourly.totals.unpriced_record_count, 1);
    assert_eq!(hourly.totals.cost_microunits, 1_400);
    assert_eq!(hourly.totals.cache_savings_microunits, 420);
    assert_eq!(hourly.totals.uncached_input_tokens, 600);
    assert_eq!(hourly.totals.cached_input_tokens, 150);
    assert_eq!(hourly.totals.cache_write_input_tokens, 60);
    assert_eq!(hourly.totals.output_tokens, 170);
    assert_eq!(hourly.totals.reasoning_output_tokens, 30);
    assert_eq!(hourly.totals.total_tokens, 1_010);
    assert_eq!(hourly.buckets.len(), 3);
    assert_eq!(
        hourly.buckets[0].bucket_label.as_deref(),
        Some("2026-11-01T01:00:00-04:00")
    );
    assert_eq!(
        hourly.buckets[0].provider_model.as_deref(),
        Some("claude-sonnet-4-6")
    );
    assert_eq!(hourly.buckets[0].principal_subject.as_deref(), Some("bob"));
    assert_eq!(
        hourly.buckets[1].bucket_label.as_deref(),
        Some("2026-11-01T01:00:00-04:00")
    );
    assert_eq!(
        hourly.buckets[1].provider_model.as_deref(),
        Some("gpt-5-codex")
    );
    assert_eq!(
        hourly.buckets[1].principal_subject.as_deref(),
        Some("alice")
    );
    assert_eq!(
        hourly.buckets[2].bucket_label.as_deref(),
        Some("2026-11-01T01:00:00-05:00")
    );
    assert_eq!(
        hourly.buckets[2].principal_subject.as_deref(),
        Some("alice")
    );

    // 2. Daily rollup collapses all 3 records into one 25-hour America/New_York day.
    let daily = whole_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(window_from, window_to)
                    .with_time_bucket(AiUsageTimeBucket::Day)
                    .with_timezone("America/New_York")
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("daily rollup should succeed");
    assert_eq!(daily.buckets.len(), 1);
    assert_eq!(daily.buckets[0].bucket_label.as_deref(), Some("2026-11-01"));
    assert_eq!(
        daily.buckets[0].bucket_end.unwrap() - daily.buckets[0].bucket_start.unwrap(),
        25 * 3600
    );
    assert_eq!(daily.buckets[0].session_count, 2);
    assert_eq!(daily.distinct_session_count, 2);

    // 3. Cross-tenant negative tests (m4): both usage_rollup and usage_details refuse
    //    a principal from another tenant with Forbidden even under WholeScope policy.
    let cross_tenant_rollup = whole_service
        .usage_rollup(
            &mallory_other_tenant,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput::new(window_from, window_to))
                .unwrap(),
        )
        .await
        .expect_err("cross-tenant usage_rollup must fail closed");
    assert!(matches!(cross_tenant_rollup, AiError::Forbidden));

    let cross_tenant_details = whole_service
        .usage_details(
            &mallory_other_tenant,
            scope.clone(),
            AiUsageDetailFilter::default(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect_err("cross-tenant usage_details must fail closed");
    assert!(matches!(cross_tenant_details, AiError::Forbidden));

    // 4. OwnPrincipal restricts to caller's rows, redacts principal_subject even when requested,
    //    refuses probing another principal via filter, and isolates usage_details on both
    //    Orm and External sources (m4).
    let own_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::OwnPrincipal)),
    );
    let own = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(window_from, window_to)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("UTC")
                    .with_group_by(vec![AiUsageRollupDimension::PrincipalSubject])
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("own principal rollup should succeed");
    assert_eq!(own.totals.record_count, 2);
    assert_eq!(own.distinct_session_count, 1);
    assert!(
        own.buckets
            .iter()
            .all(|b| b.principal_subject.is_none() && b.principal_kind.is_none()),
        "OwnPrincipal must redact principal identity in buckets"
    );

    let own_orm_details = own_service
        .usage_details(
            &alice,
            scope.clone(),
            AiUsageDetailFilter::validate(
                AiUsageDetailFilterInput::new().with_source(AiUsageRecordSource::Orm),
            )
            .unwrap(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("OwnPrincipal ORM details should succeed");
    assert_eq!(own_orm_details.edges.len(), 1);
    assert_eq!(own_orm_details.edges[0].node.principal_subject, "alice");

    let own_ext_details = own_service
        .usage_details(
            &alice,
            scope.clone(),
            AiUsageDetailFilter::validate(
                AiUsageDetailFilterInput::new().with_source(AiUsageRecordSource::External),
            )
            .unwrap(),
            KeysetConnectionInput {
                first: Some(10),
                ..Default::default()
            }
            .validate(50, 200)
            .unwrap(),
        )
        .await
        .expect("OwnPrincipal External details should succeed");
    assert_eq!(own_ext_details.edges.len(), 2);
    assert!(
        own_ext_details
            .edges
            .iter()
            .all(|edge| edge.node.principal_subject == "alice"),
        "OwnPrincipal External details must hide Bob's rows"
    );

    let probe_bob = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(window_from, window_to).with_principal_subject("bob"),
            )
            .unwrap(),
        )
        .await
        .expect_err("OwnPrincipal must refuse filtering by another principal");
    assert!(matches!(probe_bob, AiError::Forbidden));

    // 5. Denied policy fails closed.
    let denied_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::Denied)),
    );
    let denied = denied_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput::new(window_from, window_to))
                .unwrap(),
        )
        .await
        .expect_err("Denied policy must fail closed");
    assert!(matches!(denied, AiError::Forbidden));

    // 6. max_buckets truncates buckets while keeping exact totals and distinct_session_count.
    let capped = whole_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(window_from, window_to)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("America/New_York")
                    .with_group_by(vec![AiUsageRollupDimension::ProviderModel])
                    .with_max_buckets(1),
            )
            .unwrap(),
        )
        .await
        .expect("max_buckets cap should succeed");
    assert_eq!(capped.buckets.len(), 1);
    assert!(capped.buckets_truncated);
    assert_eq!(capped.totals.record_count, 3);
    assert_eq!(capped.distinct_session_count, 2);

    // 7. Row-scan limit fails closed instead of returning silent partial totals.
    let tight = whole_service.with_limits(AiUsageRollupLimits::new(2, 10).unwrap());
    let overflow = tight
        .usage_rollup(
            &alice,
            scope,
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput::new(window_from, window_to))
                .unwrap(),
        )
        .await
        .expect_err("exceeding max_rows_scanned must fail closed");
    assert!(matches!(overflow, AiError::InvalidInput(_)));
}

#[tokio::test]
async fn graphql_rollup_root_enforces_auth_naming_and_control_plane_registration() {
    // Control-plane root registration blocks tool execution against both new root fields.
    let root_fields = ai_control_plane_root_fields();
    #[cfg(not(graphql_case_pascal))]
    {
        assert!(root_fields.contains("aiUsageRollup"));
        assert!(root_fields.contains("aiUsageDetails"));
    }
    #[cfg(graphql_case_pascal)]
    {
        assert!(root_fields.contains("AiUsageRollup"));
        assert!(root_fields.contains("AiUsageDetails"));
    }

    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let scope = AiScope::new("tenant", "ws-gql").with_tenant_id("tenant-1");

    let discovery = TestHarnessDiscovery::new(vec![harness_view(
        "codex-gql",
        AiHarnessDriverKind::CODEX,
        true,
        AiHarnessUsageAccess::Allowed,
    )]);
    let ingest = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "gql-k-1",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-gql").unwrap(),
                    ProviderKind::LocalHarness,
                    "gql-sess-1",
                    "gpt-5-codex",
                    1_780_000_000,
                )
                .with_tokens(100, 25, 5, 30, 10)
                .with_cost_microunits(777)
                .with_cache_savings_microunits(88),
            ],
        ))
        .await
        .unwrap();

    let rollup_service: Arc<dyn AiUsageRollupService> = Arc::new(OrmAiUsageRollupService::new(
        database,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    ));
    let schema = Schema::build(AiUsageRollupQueryRoot, EmptyMutation, EmptySubscription)
        .data(rollup_service)
        .finish();

    #[cfg(not(graphql_case_pascal))]
    let query = r#"{
        aiUsageRollup(
            scope: { kind: "tenant", id: "ws-gql", tenantId: "tenant-1" }
            query: {
                createdFrom: 1779996400
                createdTo: 1780003600
                timeBucket: HOUR
                timezone: "UTC"
                groupBy: [HARNESS_KIND, PROVIDER_MODEL]
            }
        ) {
            distinctSessionCount
            bucketsTruncated
            totals {
                uncachedInputTokens
                cachedInputTokens
                cacheWriteInputTokens
                outputTokens
                reasoningOutputTokens
                totalTokens
                costMicrounits
                cacheSavingsMicrounits
                recordCount
                unpricedRecordCount
            }
            buckets {
                harnessKind
                providerModel
                sessionCount
                totalTokens
            }
        }
        aiUsageDetails(
            scope: { kind: "tenant", id: "ws-gql", tenantId: "tenant-1" }
            filter: { source: EXTERNAL }
        ) {
            edges {
                node {
                    source
                    dedupeKey
                    externalSessionId
                    totalTokens
                }
            }
        }
    }"#;
    #[cfg(graphql_case_pascal)]
    let query = r#"{
        AiUsageRollup(
            Scope: { Kind: "tenant", Id: "ws-gql", TenantId: "tenant-1" }
            Query: {
                CreatedFrom: 1779996400
                CreatedTo: 1780003600
                TimeBucket: Hour
                Timezone: "UTC"
                GroupBy: [HarnessKind, ProviderModel]
            }
        ) {
            DistinctSessionCount
            BucketsTruncated
            Totals {
                UncachedInputTokens
                CachedInputTokens
                CacheWriteInputTokens
                OutputTokens
                ReasoningOutputTokens
                TotalTokens
                CostMicrounits
                CacheSavingsMicrounits
                RecordCount
                UnpricedRecordCount
            }
            Buckets {
                HarnessKind
                ProviderModel
                SessionCount
                TotalTokens
            }
        }
        AiUsageDetails(
            Scope: { Kind: "tenant", Id: "ws-gql", TenantId: "tenant-1" }
            Filter: { Source: External }
        ) {
            Edges {
                Node {
                    Source
                    DedupeKey
                    ExternalSessionId
                    TotalTokens
                }
            }
        }
    }"#;

    // Unauthenticated fails closed.
    let unauth = schema.execute(query).await;
    assert!(!unauth.errors.is_empty());

    // Missing service fails closed.
    let no_svc = Schema::build(AiUsageRollupQueryRoot, EmptyMutation, EmptySubscription)
        .finish()
        .execute(Request::new(query).data(alice.clone()))
        .await;
    assert!(!no_svc.errors.is_empty());

    // Authenticated query succeeds with exact values.
    let ok = schema.execute(Request::new(query).data(alice)).await;
    assert!(ok.errors.is_empty(), "{:?}", ok.errors);
    let data = ok.data.into_json().unwrap();
    #[cfg(not(graphql_case_pascal))]
    {
        assert_eq!(data["aiUsageRollup"]["distinctSessionCount"], 1);
        assert_eq!(data["aiUsageRollup"]["totals"]["totalTokens"], 170);
        assert_eq!(data["aiUsageRollup"]["totals"]["costMicrounits"], 777);
        assert_eq!(
            data["aiUsageRollup"]["totals"]["cacheSavingsMicrounits"],
            88
        );
        assert_eq!(
            data["aiUsageDetails"]["edges"][0]["node"]["dedupeKey"],
            "gql-k-1"
        );
    }
    #[cfg(graphql_case_pascal)]
    {
        assert_eq!(data["AiUsageRollup"]["DistinctSessionCount"], 1);
        assert_eq!(data["AiUsageRollup"]["Totals"]["TotalTokens"], 170);
        assert_eq!(data["AiUsageRollup"]["Totals"]["CostMicrounits"], 777);
        assert_eq!(
            data["AiUsageRollup"]["Totals"]["CacheSavingsMicrounits"],
            88
        );
        assert_eq!(
            data["AiUsageDetails"]["Edges"][0]["Node"]["DedupeKey"],
            "gql-k-1"
        );
    }
}

#[tokio::test]
async fn backup_restore_and_additive_upgrade_from_0_88_0_to_0_90_0() {
    let module = AiSchemaModule;
    // Simulate a 0.88.0 schema: 52 tables (without graphql_orm_ai_external_usage_entries)
    // and graphql_orm_ai_usage_entries without the 5 new additive columns or created_id index.
    let pre_090_entities = module
        .entities()
        .iter()
        .copied()
        .filter(|entity| entity.table_name != "graphql_orm_ai_external_usage_entries")
        .collect::<Vec<_>>();
    assert_eq!(pre_090_entities.len(), 52);

    // 1. Create a 0.88.0 SQLite store, drop the 5 new usage columns and new index via
    //    exact table recreation so the store genuinely matches 0.88.0 DDL, then seed a
    //    legacy 0.88.0 usage row.
    let old_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("old SQLite should open");
    let old_plan = old_db
        .schema()
        .plan_migration_to_entities("ai-088-base", "AI 0.88.0 base", &pre_090_entities)
        .await
        .expect("base plan should succeed");
    old_db
        .schema()
        .apply_migration(&old_plan, ApplyOptions::default())
        .await
        .expect("base plan should apply");

    // Recreate graphql_orm_ai_usage_entries using the exact 0.88.0 DDL (stripping only the
    // 5 newly added 0.90.0 columns from the generated CREATE TABLE statement).
    let generated_usage_ddl = old_plan
        .statements
        .iter()
        .find(|stmt| {
            stmt.starts_with("CREATE TABLE") && stmt.contains("graphql_orm_ai_usage_entries")
        })
        .expect("plan should contain graphql_orm_ai_usage_entries CREATE TABLE")
        .clone();
    let legacy_088_ddl = strip_columns_from_sqlite_create_table(
        &generated_usage_ddl,
        &[
            "cache_write_input_tokens",
            "reasoning_output_tokens",
            "harness_kind",
            "provider_instance_id",
            "cache_savings_microunits",
        ],
    );
    graphql_orm::sqlx::query("DROP TABLE graphql_orm_ai_usage_entries")
        .execute(old_db.pool())
        .await
        .expect("drop usage table");
    graphql_orm::sqlx::query(&legacy_088_ddl)
        .execute(old_db.pool())
        .await
        .expect("0.88.0 usage table DDL should run");

    let legacy_usage_id = Uuid::new_v4();
    let legacy_res_id = Uuid::new_v4();
    let legacy_session_id = Uuid::new_v4();
    let legacy_ts: i64 = 1_780_000_000;
    graphql_orm::sqlx::query(
        "INSERT INTO graphql_orm_ai_usage_entries \
         (id, budget_reservation_id, scope_kind, scope_id, tenant_id, principal_kind, \
          principal_subject, session_id, run_id, provider_kind, provider_model, \
          input_tokens, cached_input_tokens, output_tokens, tool_units, image_units, \
          cost_microunits, created_at) \
         VALUES (?, ?, 'tenant', 'ws-restore', 'tenant-1', 'user', 'alice', ?, NULL, \
                 'openai', 'gpt-5', 1000, 250, 300, 1, 0, 5000, ?)",
    )
    .bind(legacy_usage_id.to_string())
    .bind(legacy_res_id.to_string())
    .bind(legacy_session_id.to_string())
    .bind(legacy_ts)
    .execute(old_db.pool())
    .await
    .expect("legacy 0.88.0 usage row should insert");

    // 2. Plan & apply the 0.88.0 -> 0.90.0 upgrade on the restored 0.88.0 store.
    //    Verify every step is strictly Additive (no destructive or risky steps) and replans empty.
    let upgrade_plan = old_db
        .schema()
        .plan_migration_to_entities("ai-090", "AI 0.90.0 usage rollups", module.entities())
        .await
        .expect("0.88.0 -> 0.90.0 upgrade should plan");
    assert!(
        !upgrade_plan.steps.is_empty(),
        "upgrade plan must include additive columns, index, and new external table"
    );
    assert!(
        upgrade_plan
            .steps
            .iter()
            .all(|step| step.risk == MigrationRisk::Additive),
        "0.88.0 -> 0.90.0 upgrade must be strictly additive: {:?}",
        upgrade_plan.steps
    );
    old_db
        .schema()
        .apply_migration(&upgrade_plan, ApplyOptions::default())
        .await
        .expect("0.88.0 -> 0.90.0 additive upgrade should apply");
    let replan = old_db
        .schema()
        .plan_migration_to_entities("ai-090-replan", "replan", module.entities())
        .await
        .expect("replan after upgrade should succeed");
    assert!(replan.steps.is_empty(), "{:?}", replan.statements);

    // Restore fact collector succeeds cleanly on the upgraded store.
    let catalog = SchemaModuleCatalog::compose(&[&module]).unwrap();
    let fingerprint = catalog.modules()[0].fingerprint.clone();
    let facts = OrmAiRestoreFactCollector::new(old_db.clone())
        .collect(&fingerprint)
        .await
        .expect("restore fact collector should succeed after 0.90.0 upgrade");
    assert_eq!(facts.run_count(), 0);
    open_test_epoch(&old_db).await;

    // 3. Legacy 0.88.0 row rolls up cleanly with default 0 sub-channels alongside a newly
    //    ingested 0.90.0 external record.
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let scope = AiScope::new("tenant", "ws-restore").with_tenant_id("tenant-1");

    let discovery = TestHarnessDiscovery::new(vec![harness_view(
        "codex-restore",
        AiHarnessDriverKind::CODEX,
        true,
        AiHarnessUsageAccess::Allowed,
    )]);
    let ingest = OrmAiExternalUsageIngestionService::new(old_db.clone(), discovery);
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "restore-ext-1",
                    AiHarnessDriverKind::codex(),
                    AiHarnessInstanceId::new("codex-restore").unwrap(),
                    ProviderKind::LocalHarness,
                    "ext-sess-restore",
                    "gpt-5-codex",
                    legacy_ts + 60,
                )
                .with_tokens(400, 100, 25, 80, 20)
                .with_cost_microunits(1_200)
                .with_cache_savings_microunits(300),
            ],
        ))
        .await
        .expect("external ingestion should work on upgraded store");

    let rollup_service = OrmAiUsageRollupService::new(
        old_db.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let rollup = rollup_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(legacy_ts - 3600, legacy_ts + 3600)
                    .with_time_bucket(AiUsageTimeBucket::Hour)
                    .with_timezone("UTC")
                    .with_group_by(vec![AiUsageRollupDimension::Source])
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("rollup over upgraded 0.88.0 + new 0.90.0 rows should succeed");
    assert_eq!(rollup.distinct_session_count, 2);
    assert_eq!(rollup.totals.record_count, 2);
    // Legacy row: 750 uncached + 250 cached + 0 cache_write + 300 output + 0 reasoning = 1300
    // External row: 400 uncached + 100 cached + 25 cache_write + 80 output + 20 reasoning = 625
    assert_eq!(rollup.totals.uncached_input_tokens, 1_150);
    assert_eq!(rollup.totals.cached_input_tokens, 350);
    assert_eq!(rollup.totals.cache_write_input_tokens, 25);
    assert_eq!(rollup.totals.output_tokens, 380);
    assert_eq!(rollup.totals.reasoning_output_tokens, 20);
    assert_eq!(rollup.totals.total_tokens, 1_925);
    assert_eq!(rollup.totals.cost_microunits, 6_200);
    assert_eq!(rollup.totals.cache_savings_microunits, 300);

    // 4. Full 0.90.0 portable backup & restore roundtrip preserves both tables cleanly.
    let snap_schema = old_db.schema_snapshot("ai-090", module.entities());
    let mut snap = old_db.begin_consistent_snapshot().await.unwrap();
    let mut exported = BTreeMap::new();
    for descriptor in old_db.list_backup_entities(module.entities()) {
        let rows = old_db
            .export_table_rows(&mut snap, &descriptor)
            .await
            .unwrap();
        exported.insert(descriptor.table_name, rows);
    }
    drop(snap);

    let restored_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    let fresh_plan = restored_db
        .schema()
        .plan_migration_to_entities("ai-090", "AI 0.90.0 fresh", module.entities())
        .await
        .unwrap();
    restored_db
        .schema()
        .apply_migration(&fresh_plan, ApplyOptions::default())
        .await
        .unwrap();
    let dest_schema = restored_db.schema_snapshot("ai-090", module.entities());
    restored_db
        .restore_backup_rows(
            &snap_schema,
            &dest_schema,
            &mut exported,
            &RestoreContext::empty_database(),
        )
        .await
        .expect("0.90.0 backup should restore cleanly");

    let restored_rollups = OrmAiUsageRollupService::new(
        restored_db,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let after_restore = restored_rollups
        .usage_rollup(
            &alice,
            scope,
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(legacy_ts - 3600, legacy_ts + 3600)
                    .with_timezone("UTC")
                    .with_source(AiUsageSourceFilter::All),
            )
            .unwrap(),
        )
        .await
        .expect("restored 0.90.0 rollup should succeed");
    assert_eq!(after_restore.totals, rollup.totals);
    assert_eq!(after_restore.distinct_session_count, 2);
}

fn user_opt_tenant(subject: &str, tenant_id: Option<&str>) -> AuthPrincipal {
    let now = OffsetDateTime::now_utc();
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:test:loa:2".to_owned()),
        Some("test".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("valid assurance");
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_roles(vec!["admin".to_owned()])
            .with_session(SessionContext::default().with_assurance(assurance))
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                auth_time: Some(now.unix_timestamp()),
                amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                acr: Some("urn:test:loa:2".to_owned()),
                tenant_id: tenant_id.map(str::to_owned),
                ..AccessTokenMetadata::default()
            }),
    )
}

/// Writers on separate connections to one database file, so their transactions
/// really overlap. The PostgreSQL and SQL Server race is in `durable_parity`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_duplicate_ingestion_on_separate_connections_counts_usage_once() {
    const WRITERS: usize = 4;
    const RECORDS: usize = 6;
    const ROUNDS: usize = 5;

    let directory = tempfile::tempdir().expect("temporary directory");
    let database = migrate(
        Database::<SqliteBackend>::connect_sqlite_with_options(
            &format!(
                "sqlite://{}?mode=rwc",
                directory.path().join("race.db").display()
            ),
            ConnectionOptions::default().max_connections(8),
        )
        .await
        .expect("file-backed SQLite should open"),
    )
    .await;
    let ingestion = Arc::new(OrmAiExternalUsageIngestionService::new(
        database.clone(),
        TestHarnessDiscovery::new(vec![harness_view(
            "codex-race",
            "codex",
            true,
            AiHarnessUsageAccess::Allowed,
        )]),
    ));
    let alice = user_opt_tenant("alice", Some("tenant-a"));
    let scope = AiScope::new("tenant", "ws-race").with_tenant_id("tenant-a");
    let ts = utc_ts(2026, Month::May, 10, 12, 0, 0);

    for round in 0..ROUNDS {
        let batch = (0..RECORDS)
            .map(|index| {
                AiExternalUsageRecordInput::new(
                    format!("race-{round}-{index}"),
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-race").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-race",
                    "gpt-5.4",
                    ts + index as i64,
                )
                .with_tokens(100, 0, 0, 50, 0)
            })
            .collect::<Vec<_>>();
        let barrier = Arc::new(tokio::sync::Barrier::new(WRITERS));
        let mut writers = tokio::task::JoinSet::new();
        for _ in 0..WRITERS {
            let (ingestion, barrier) = (ingestion.clone(), barrier.clone());
            let request =
                AiExternalUsageIngestionRequest::new(scope.clone(), alice.clone(), batch.clone());
            writers.spawn(async move {
                barrier.wait().await;
                ingestion.ingest_external_usage(request).await
            });
        }
        let (mut inserted, mut skipped) = (0, 0);
        while let Some(outcome) = writers.join_next().await {
            let outcome = outcome
                .expect("writer should not panic")
                .expect("an exact duplicate batch should succeed");
            inserted += outcome.inserted_count;
            skipped += outcome.duplicate_skipped_count;
        }
        assert_eq!((inserted, skipped), (RECORDS, RECORDS * (WRITERS - 1)));
    }

    let rollup = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    )
    .usage_rollup(
        &alice,
        scope,
        AiUsageRollupQuery::try_from(
            AiUsageRollupQueryInput::new(ts - 60, ts + 3600)
                .with_timezone("UTC")
                .with_source(AiUsageSourceFilter::ExternalOnly),
        )
        .unwrap(),
    )
    .await
    .expect("rollup should succeed");
    assert_eq!(rollup.totals.record_count, (RECORDS * ROUNDS) as i64);
    assert_eq!(
        rollup.totals.uncached_input_tokens,
        100 * (RECORDS * ROUNDS) as i64
    );
}

#[tokio::test]
async fn external_usage_ingestion_conflict_partway_rolls_back_entire_batch() {
    let database = setup_db().await;
    let discovery = TestHarnessDiscovery::new(vec![harness_view(
        "codex-atomic",
        "codex",
        true,
        AiHarnessUsageAccess::Allowed,
    )]);
    let ingestion = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);
    let rollups = OrmAiUsageRollupService::new(
        database,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let alice = user_opt_tenant("alice", Some("tenant-a"));
    let scope = AiScope::new("tenant", "ws-atomic").with_tenant_id("tenant-a");
    let ts = utc_ts(2026, Month::May, 10, 12, 0, 0);

    // Seed one persisted record whose dedupe key will later conflict.
    let seeded = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-existing-conflict",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-atomic").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-seed",
                    "gpt-5.4",
                    ts,
                )
                .with_tokens(100, 0, 0, 50, 0),
            ],
        ))
        .await
        .expect("seed ingest should succeed");
    assert_eq!(seeded.inserted_count, 1);

    // Submit a batch where record #0 (`dedupe-aaa-new`, sorts BEFORE
    // `dedupe-existing-conflict`) is new and record #1 conflicts on payload.
    // Because the batch must be atomic, record #0 must be rolled back too.
    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-aaa-new",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-atomic").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-new",
                    "gpt-5.4",
                    ts + 60,
                )
                .with_tokens(777, 0, 0, 222, 0),
                AiExternalUsageRecordInput::new(
                    "dedupe-existing-conflict",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-atomic").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-seed",
                    "gpt-5.4",
                    ts,
                )
                // Different token count triggers Conflict partway through batch.
                .with_tokens(999, 0, 0, 50, 0),
            ],
        ))
        .await
        .expect_err("mismatched dedupe_key partway through batch must fail with Conflict");
    assert!(matches!(err, AiError::Conflict));

    // Verify ZERO records from the conflicted batch were committed.
    let rollup = rollups
        .usage_rollup(
            &alice,
            scope,
            AiUsageRollupQuery::try_from(
                AiUsageRollupQueryInput::new(ts - 60, ts + 3600)
                    .with_timezone("UTC")
                    .with_source(AiUsageSourceFilter::ExternalOnly),
            )
            .unwrap(),
        )
        .await
        .expect("rollup after conflicted batch should succeed");
    assert_eq!(
        rollup.totals.record_count, 1,
        "earlier record in conflicted batch must have rolled back"
    );
    assert_eq!(rollup.totals.uncached_input_tokens, 100);
    assert_eq!(rollup.totals.output_tokens, 50);
}

#[tokio::test]
async fn external_usage_ingestion_ignores_unrelated_broken_harnesses_and_resolves_only_referenced()
{
    let database = setup_db().await;
    let alice = user_opt_tenant("alice", Some("tenant-a"));
    let scope = AiScope::new("tenant", "ws-selective").with_tenant_id("tenant-a");
    let ts = utc_ts(2026, Month::May, 11, 12, 0, 0);

    // 1. Default `resolve_harnesses` (via `list_harnesses`): unrelated broken
    //    entries (control characters in display_name + duplicate unrelated IDs)
    //    must NOT block ingestion for a consented referenced instance.
    let mut broken_unrelated = harness_view(
        "broken-unrelated",
        "claude_code",
        true,
        AiHarnessUsageAccess::Allowed,
    );
    broken_unrelated.display_name = "bad\x00name".to_owned();
    let duplicate_unrelated = harness_view(
        "broken-unrelated",
        "claude_code",
        true,
        AiHarnessUsageAccess::Allowed,
    );
    let healthy = harness_view(
        "codex-healthy",
        "codex",
        true,
        AiHarnessUsageAccess::Allowed,
    );
    let discovery = TestHarnessDiscovery::new(vec![
        broken_unrelated.clone(),
        duplicate_unrelated,
        healthy.clone(),
    ]);
    let ingestion = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);

    let outcome = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-unrelated-broken-ok",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-healthy").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-1",
                    "gpt-5.4",
                    ts,
                )
                .with_tokens(120, 0, 0, 30, 0),
            ],
        ))
        .await
        .expect("unrelated broken/duplicate harnesses must not block consented referenced ingest");
    assert_eq!(outcome.inserted_count, 1);

    // Referencing the broken/duplicate instance itself MUST still fail closed.
    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![AiExternalUsageRecordInput::new(
                "dedupe-ref-broken",
                AiHarnessDriverKind::new("claude_code").unwrap(),
                AiHarnessInstanceId::new("broken-unrelated").unwrap(),
                ProviderKind::Anthropic,
                "ext-sess-2",
                "claude-sonnet-4-6",
                ts,
            )],
        ))
        .await
        .expect_err("referencing a broken/invalid harness instance must still fail closed");
    assert!(matches!(err, AiError::InvalidInput(_)));

    // Duplicate IDs for a REFERENCED instance must still fail closed.
    let dup_ref_discovery = TestHarnessDiscovery::new(vec![healthy.clone(), healthy.clone()]);
    let dup_ref_ingestion =
        OrmAiExternalUsageIngestionService::new(database.clone(), dup_ref_discovery);
    let err = dup_ref_ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope.clone(),
            alice.clone(),
            vec![AiExternalUsageRecordInput::new(
                "dedupe-ref-dup",
                AiHarnessDriverKind::new("codex").unwrap(),
                AiHarnessInstanceId::new("codex-healthy").unwrap(),
                ProviderKind::OpenAi,
                "ext-sess-3",
                "gpt-5.4",
                ts,
            )],
        ))
        .await
        .expect_err("duplicate IDs for a referenced harness must still fail closed");
    assert!(matches!(err, AiError::InvalidConfiguration(_)));

    // 2. Custom `resolve_harnesses` override: `list_harnesses` fails because an
    //    unrelated harness probe is broken, while `resolve_harnesses` resolves
    //    only the requested instance IDs and succeeds cleanly.
    struct SelectiveDiscovery {
        healthy: AiInstalledHarnessView,
        requested: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait]
    impl AiHarnessDiscoveryService for SelectiveDiscovery {
        async fn list_harnesses(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
        ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
            Err(AiError::InvalidConfiguration(
                "unrelated broken harness failed full discovery probe".to_owned(),
            ))
        }

        async fn resolve_harnesses(
            &self,
            _principal: &AuthPrincipal,
            _scope: AiScope,
            instance_ids: &[AiHarnessInstanceId],
        ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
            let mut req = self.requested.lock().unwrap();
            req.extend(instance_ids.iter().map(|id| id.as_str().to_owned()));
            Ok(instance_ids
                .iter()
                .filter(|id| id.as_str() == self.healthy.instance_id)
                .map(|_| self.healthy.clone())
                .collect())
        }
    }

    let selective = Arc::new(SelectiveDiscovery {
        healthy,
        requested: std::sync::Mutex::new(Vec::new()),
    });
    let selective_ingestion = OrmAiExternalUsageIngestionService::new(database, selective.clone());
    let outcome = selective_ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            scope,
            alice,
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-selective-override",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-healthy").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-sess-4",
                    "gpt-5.4",
                    ts,
                )
                .with_tokens(50, 0, 0, 10, 0),
            ],
        ))
        .await
        .expect("resolve_harnesses override must succeed without invoking failing list_harnesses");
    assert_eq!(outcome.inserted_count, 1);
    assert_eq!(
        *selective.requested.lock().unwrap(),
        vec!["codex-healthy".to_owned()]
    );
}

#[tokio::test]
async fn scope_key_bounds_reject_over_maximum_and_accept_maximum_on_sqlite() {
    let database = setup_db().await;
    let discovery = TestHarnessDiscovery::new(vec![harness_view(
        "codex-scope-max",
        "codex",
        true,
        AiHarnessUsageAccess::Allowed,
    )]);
    let ingestion = OrmAiExternalUsageIngestionService::new(database.clone(), discovery);
    let rollups = OrmAiUsageRollupService::new(
        database,
        Arc::new(FixedUsageAccess(AiUsageReadAccess::WholeScope)),
    );
    let ts = utc_ts(2026, Month::May, 12, 12, 0, 0);

    // Exact maximum 3-part scope: 128 + 320 + 320 = 768 UTF-16 units = 1,536 bytes.
    let max_tenant = "t".repeat(320);
    let max_scope =
        AiScope::new("k".repeat(128), "s".repeat(320)).with_tenant_id(max_tenant.clone());
    let max_user = user_opt_tenant("alice-max", Some(&max_tenant));
    let outcome = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            max_scope.clone(),
            max_user.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-max-three-part",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-scope-max").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-max-1",
                    "gpt-5.4",
                    ts,
                )
                .with_tokens(10, 0, 0, 5, 0),
            ],
        ))
        .await
        .expect("maximum-allowed 3-part scope must ingest cleanly");
    assert_eq!(outcome.inserted_count, 1);

    // Exact maximum single-column scope without tenant: 128 + 450 = 578 UTF-16 units.
    let max_no_tenant_scope = AiScope::new("k".repeat(128), "s".repeat(450));
    let no_tenant_user = user_opt_tenant("alice-notenant", None);
    let outcome = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            max_no_tenant_scope.clone(),
            no_tenant_user.clone(),
            vec![
                AiExternalUsageRecordInput::new(
                    "dedupe-max-single",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-scope-max").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-max-2",
                    "gpt-5.4",
                    ts,
                )
                .with_tokens(20, 0, 0, 5, 0),
            ],
        ))
        .await
        .expect("maximum-allowed 450-unit scope without tenant must ingest cleanly");
    assert_eq!(outcome.inserted_count, 1);

    // Over combined UTF-16 byte budget (128 + 321 + 320 -> 1,538 > 1,536).
    let over_combined =
        AiScope::new("k".repeat(128), "s".repeat(321)).with_tenant_id(max_tenant.clone());
    let err = ingestion
        .ingest_external_usage(AiExternalUsageIngestionRequest::new(
            over_combined.clone(),
            max_user.clone(),
            vec![AiExternalUsageRecordInput::new(
                "dedupe-over-combined",
                AiHarnessDriverKind::new("codex").unwrap(),
                AiHarnessInstanceId::new("codex-scope-max").unwrap(),
                ProviderKind::OpenAi,
                "ext-over-1",
                "gpt-5.4",
                ts,
            )],
        ))
        .await
        .expect_err("over-combined-budget scope must fail validation");
    assert!(matches!(err, AiError::InvalidInput(_)));
    assert!(matches!(
        rollups
            .usage_rollup(
                &max_user,
                over_combined,
                AiUsageRollupQuery::try_from(AiUsageRollupQueryInput::new(ts - 60, ts + 60))
                    .unwrap(),
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));

    // Over per-column NVARCHAR(450) ceiling (451 UTF-16 units).
    let over_column = AiScope::new("tenant", "s".repeat(451));
    assert!(matches!(
        ingestion
            .ingest_external_usage(AiExternalUsageIngestionRequest::new(
                over_column.clone(),
                no_tenant_user.clone(),
                vec![AiExternalUsageRecordInput::new(
                    "dedupe-over-column",
                    AiHarnessDriverKind::new("codex").unwrap(),
                    AiHarnessInstanceId::new("codex-scope-max").unwrap(),
                    ProviderKind::OpenAi,
                    "ext-over-2",
                    "gpt-5.4",
                    ts,
                )],
            ))
            .await,
        Err(AiError::InvalidInput(_))
    ));

    // Verify `AiUsageDetailView` Default and constructor usability.
    let id = Uuid::new_v4();
    let detail = AiUsageDetailView::new(id, AiUsageRecordSource::External, ts);
    assert_eq!(detail.id, id);
    assert_eq!(detail.source, AiUsageRecordSource::External);
    assert_eq!(detail.created_at, ts);
    assert_eq!(detail.total_tokens, 0);
    let defaulted = AiUsageDetailView::default();
    assert_eq!(defaulted.source, AiUsageRecordSource::Orm);
    assert_eq!(defaulted.id, Uuid::nil());
}

fn strip_columns_from_sqlite_create_table(ddl: &str, removed: &[&str]) -> String {
    let open = ddl.find('(').expect("CREATE TABLE has '('");
    let close = ddl.rfind(')').expect("CREATE TABLE has ')'");
    let prefix = &ddl[..=open];
    let body = &ddl[open + 1..close];
    let suffix = &ddl[close..];

    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in body.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                parts.push(body[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = body[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    let kept: Vec<&str> = parts
        .into_iter()
        .filter(|part| {
            let first = part
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .trim_matches('"');
            !removed.contains(&first)
        })
        .collect();
    format!("{prefix}{}{suffix}", kept.join(", "))
}
