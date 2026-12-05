//! Phase 2 usage sub-channels, IANA-timezone rollups, external ingestion,
//! GraphQL control-plane root, and 0.88.0 -> 0.90.0 backup/restore tests
//! (#1055, ADR-0016).

#![cfg(feature = "sqlite")]

use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, FixedClock, MfaAcceptance,
    RecentMfaPolicy, ResolvedPrincipal, SessionAssurance, SessionContext, SystemClock,
};
use async_graphql::{EmptyMutation, EmptySubscription, Request, Schema};
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use graphql_orm::db::Database;
use graphql_orm::graphql::orm::{
    ApplyOptions, GraphqlOrmBackupRuntime, MigrationRisk, OrmSchemaModule, RestoreContext,
    SchemaModuleCatalog,
};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use graphql_orm::prelude::SqliteBackend;
use graphql_orm_ai::*;
use time::{Duration, OffsetDateTime};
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

async fn setup_db() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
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
    AuthPrincipal::User(AuthUser {
        user_id: subject.to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec!["admin".to_owned()],
        scopes: vec![],
        session: SessionContext::default().with_assurance(assurance),
        token_claims: AccessTokenMetadata {
            auth_time: Some(now.unix_timestamp()),
            amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
            acr: Some("urn:test:loa:2".to_owned()),
            tenant_id: Some(tenant_id.to_owned()),
            ..AccessTokenMetadata::default()
        },
    })
}

fn resolved(principal: AuthPrincipal, now: OffsetDateTime) -> ResolvedPrincipal {
    ResolvedPrincipal::new(principal.reference(), principal, now)
        .expect("resolved principal should validate")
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
) -> AiSessionId {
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
    );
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

    budget
        .reconcile_with_usage_details(
            &res_principal,
            AiBudgetReconciliation {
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
            },
            AiUsageRecordingDetails {
                cache_write_input_tokens,
                reasoning_output_tokens,
                harness_kind,
                provider_instance_id,
                cache_savings_microunits: None,
            },
        )
        .await
        .expect("reconcile_with_usage_details should succeed");

    session_id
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
    let session_id = seed_orm_budget_commit(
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
    assert_eq!(node.session_id, Some(session_id.0));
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
async fn external_ingestion_enforces_consent_idempotency_conflict_and_scope_isolation() {
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let bob = user_principal("bob", "tenant-2", now);
    let scope_a = AiScope::new("tenant", "ws-a").with_tenant_id("tenant-1");
    let scope_b = AiScope::new("tenant", "ws-b").with_tenant_id("tenant-2");

    let ingest = OrmAiExternalUsageIngestionService::new(database.clone());
    let sample = AiExternalUsageRecordInput {
        dedupe_key: "sha256-same-key-0001".to_owned(),
        harness_kind: AiHarnessDriverKind::codex(),
        provider_instance_id: AiHarnessInstanceId::new("codex-personal").unwrap(),
        provider_kind: ProviderKind::LocalHarness,
        external_session_id: "rollout-sess-1".to_owned(),
        provider_model: "gpt-5-codex".to_owned(),
        recorded_at: 1_780_000_000,
        uncached_input_tokens: 500,
        cached_input_tokens: 300,
        cache_write_input_tokens: 0,
        output_tokens: 120,
        reasoning_output_tokens: 80,
        cost_microunits: None,
        cache_savings_microunits: None,
    };

    // Unset and Denied usage consent must fail closed.
    for access in [AiHarnessUsageAccess::Unset, AiHarnessUsageAccess::Denied] {
        let err = ingest
            .ingest_external_usage(AiExternalUsageIngestionRequest {
                scope: scope_a.clone(),
                owner_principal: alice.clone(),
                usage_access: access,
                records: vec![sample.clone()],
            })
            .await
            .expect_err("unconsented ingestion must be refused");
        assert!(matches!(err, AiError::Forbidden));
    }

    // Cross-tenant owner principal mismatch must fail closed.
    let cross_tenant = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope_b.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![sample.clone()],
        })
        .await
        .expect_err("tenant mismatch must be refused");
    assert!(matches!(cross_tenant, AiError::Forbidden));

    // Allowed ingestion inserts once, and duplicate within the same batch is skipped idempotently.
    let first = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope_a.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![sample.clone(), sample.clone()],
        })
        .await
        .expect("consented ingestion should succeed");
    assert_eq!(first.inserted_count, 1);
    assert_eq!(first.duplicate_skipped_count, 1);

    // Replaying the exact same record is idempotent.
    let replay = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope_a.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![sample.clone()],
        })
        .await
        .expect("exact replay should be idempotent");
    assert_eq!(replay.inserted_count, 0);
    assert_eq!(replay.duplicate_skipped_count, 1);

    // Replaying the same dedupe_key with modified tokens in the same scope fails closed with Conflict.
    let mut tampered = sample.clone();
    tampered.output_tokens = 999;
    let conflict = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope_a.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![tampered],
        })
        .await
        .expect_err("conflicting replay must return Conflict");
    assert!(matches!(conflict, AiError::Conflict));

    // A different tenant/scope can independently use the same dedupe_key without collision or probing.
    let other_tenant = ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope_b,
            owner_principal: bob,
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![sample],
        })
        .await
        .expect("different scope dedupe namespace must be isolated");
    assert_eq!(other_tenant.inserted_count, 1);
    assert_eq!(other_tenant.duplicate_skipped_count, 0);
}

#[tokio::test]
async fn rollups_handle_dst_distinct_sessions_access_policies_and_scan_bounds() {
    let database = setup_db().await;
    let now =
        OffsetDateTime::from_unix_timestamp(OffsetDateTime::now_utc().unix_timestamp()).unwrap();
    let alice = user_principal("alice", "tenant-1", now);
    let bob = user_principal("bob", "tenant-1", now);
    let scope = AiScope::new("tenant", "ws-1").with_tenant_id("tenant-1");

    let ingest = OrmAiExternalUsageIngestionService::new(database.clone());

    // 2026-11-01 America/New_York fall-back DST day (25 hours).
    // 05:15Z = 01:15 EDT (-04:00)
    // 06:15Z = 01:15 EST (-05:00)
    let ts_edt = Utc
        .with_ymd_and_hms(2026, 11, 1, 5, 15, 0)
        .unwrap()
        .timestamp();
    let ts_est = Utc
        .with_ymd_and_hms(2026, 11, 1, 6, 15, 0)
        .unwrap()
        .timestamp();
    let window_from = Utc
        .with_ymd_and_hms(2026, 11, 1, 0, 0, 0)
        .unwrap()
        .timestamp();
    let window_to = Utc
        .with_ymd_and_hms(2026, 11, 2, 12, 0, 0)
        .unwrap()
        .timestamp();

    // Alice has one external session ("sess-shared") spanning BOTH DST hours and TWO models.
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![
                AiExternalUsageRecordInput {
                    dedupe_key: "k-1".to_owned(),
                    harness_kind: AiHarnessDriverKind::codex(),
                    provider_instance_id: AiHarnessInstanceId::new("codex-a").unwrap(),
                    provider_kind: ProviderKind::LocalHarness,
                    external_session_id: "sess-shared".to_owned(),
                    provider_model: "gpt-5-codex".to_owned(),
                    recorded_at: ts_edt,
                    uncached_input_tokens: 100,
                    cached_input_tokens: 50,
                    cache_write_input_tokens: 10,
                    output_tokens: 40,
                    reasoning_output_tokens: 20,
                    cost_microunits: Some(500),
                    cache_savings_microunits: Some(120),
                },
                AiExternalUsageRecordInput {
                    dedupe_key: "k-2".to_owned(),
                    harness_kind: AiHarnessDriverKind::codex(),
                    provider_instance_id: AiHarnessInstanceId::new("codex-a").unwrap(),
                    provider_kind: ProviderKind::LocalHarness,
                    external_session_id: "sess-shared".to_owned(),
                    provider_model: "gpt-5-mini".to_owned(),
                    recorded_at: ts_est,
                    uncached_input_tokens: 200,
                    cached_input_tokens: 0,
                    cache_write_input_tokens: 0,
                    output_tokens: 50,
                    reasoning_output_tokens: 0,
                    cost_microunits: None,
                    cache_savings_microunits: None,
                },
            ],
        })
        .await
        .expect("alice external records should ingest");

    // Bob has a separate session in the first hour.
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope.clone(),
            owner_principal: bob.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![AiExternalUsageRecordInput {
                dedupe_key: "k-3".to_owned(),
                harness_kind: AiHarnessDriverKind::claude_code(),
                provider_instance_id: AiHarnessInstanceId::new("claude-b").unwrap(),
                provider_kind: ProviderKind::Anthropic,
                external_session_id: "bob-sess".to_owned(),
                provider_model: "claude-sonnet-4-6".to_owned(),
                recorded_at: ts_edt + 60,
                uncached_input_tokens: 300,
                cached_input_tokens: 100,
                cache_write_input_tokens: 50,
                output_tokens: 80,
                reasoning_output_tokens: 10,
                cost_microunits: Some(900),
                cache_savings_microunits: Some(300),
            }],
        })
        .await
        .expect("bob external records should ingest");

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
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: Some(AiUsageTimeBucket::Hour),
                timezone: Some("America/New_York".to_owned()),
                group_by: Some(vec![
                    AiUsageRollupDimension::PrincipalSubject,
                    AiUsageRollupDimension::ProviderModel,
                ]),
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: Some(AiUsageSourceFilter::All),
                max_buckets: None,
            })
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
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: Some(AiUsageTimeBucket::Day),
                timezone: Some("America/New_York".to_owned()),
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: Some(AiUsageSourceFilter::All),
                max_buckets: None,
            })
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

    // 3. OwnPrincipal restricts to caller's rows, redacts principal_subject even when requested,
    //    and refuses probing another principal via filter.
    let own_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::OwnPrincipal)),
    );
    let own = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: Some(AiUsageTimeBucket::Hour),
                timezone: Some("UTC".to_owned()),
                group_by: Some(vec![AiUsageRollupDimension::PrincipalSubject]),
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: Some(AiUsageSourceFilter::All),
                max_buckets: None,
            })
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

    let probe_bob = own_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: None,
                timezone: None,
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: Some("bob".to_owned()),
                source: None,
                max_buckets: None,
            })
            .unwrap(),
        )
        .await
        .expect_err("OwnPrincipal must refuse filtering by another principal");
    assert!(matches!(probe_bob, AiError::Forbidden));

    // 4. Denied policy fails closed.
    let denied_service = OrmAiUsageRollupService::new(
        database.clone(),
        Arc::new(FixedUsageAccess(AiUsageReadAccess::Denied)),
    );
    let denied = denied_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: None,
                timezone: None,
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: None,
                max_buckets: None,
            })
            .unwrap(),
        )
        .await
        .expect_err("Denied policy must fail closed");
    assert!(matches!(denied, AiError::Forbidden));

    // 5. max_buckets truncates buckets while keeping exact totals and distinct_session_count.
    let capped = whole_service
        .usage_rollup(
            &alice,
            scope.clone(),
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: Some(AiUsageTimeBucket::Hour),
                timezone: Some("America/New_York".to_owned()),
                group_by: Some(vec![AiUsageRollupDimension::ProviderModel]),
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: None,
                max_buckets: Some(1),
            })
            .unwrap(),
        )
        .await
        .expect("max_buckets cap should succeed");
    assert_eq!(capped.buckets.len(), 1);
    assert!(capped.buckets_truncated);
    assert_eq!(capped.totals.record_count, 3);
    assert_eq!(capped.distinct_session_count, 2);

    // 6. Row-scan limit fails closed instead of returning silent partial totals.
    let tight = whole_service.with_limits(AiUsageRollupLimits::new(2, 10).unwrap());
    let overflow = tight
        .usage_rollup(
            &alice,
            scope,
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: window_from,
                created_to: window_to,
                time_bucket: None,
                timezone: None,
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: None,
                max_buckets: None,
            })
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

    let ingest = OrmAiExternalUsageIngestionService::new(database.clone());
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![AiExternalUsageRecordInput {
                dedupe_key: "gql-k-1".to_owned(),
                harness_kind: AiHarnessDriverKind::codex(),
                provider_instance_id: AiHarnessInstanceId::new("codex-gql").unwrap(),
                provider_kind: ProviderKind::LocalHarness,
                external_session_id: "gql-sess-1".to_owned(),
                provider_model: "gpt-5-codex".to_owned(),
                recorded_at: 1_780_000_000,
                uncached_input_tokens: 100,
                cached_input_tokens: 25,
                cache_write_input_tokens: 5,
                output_tokens: 30,
                reasoning_output_tokens: 10,
                cost_microunits: Some(777),
                cache_savings_microunits: Some(88),
            }],
        })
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
    // and graphql_orm_ai_usage_entries without the 5 new additive columns or scope_created index.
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

    let ingest = OrmAiExternalUsageIngestionService::new(old_db.clone());
    ingest
        .ingest_external_usage(AiExternalUsageIngestionRequest {
            scope: scope.clone(),
            owner_principal: alice.clone(),
            usage_access: AiHarnessUsageAccess::Allowed,
            records: vec![AiExternalUsageRecordInput {
                dedupe_key: "restore-ext-1".to_owned(),
                harness_kind: AiHarnessDriverKind::codex(),
                provider_instance_id: AiHarnessInstanceId::new("codex-restore").unwrap(),
                provider_kind: ProviderKind::LocalHarness,
                external_session_id: "ext-sess-restore".to_owned(),
                provider_model: "gpt-5-codex".to_owned(),
                recorded_at: legacy_ts + 60,
                uncached_input_tokens: 400,
                cached_input_tokens: 100,
                cache_write_input_tokens: 25,
                output_tokens: 80,
                reasoning_output_tokens: 20,
                cost_microunits: Some(1_200),
                cache_savings_microunits: Some(300),
            }],
        })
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
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: legacy_ts - 3600,
                created_to: legacy_ts + 3600,
                time_bucket: Some(AiUsageTimeBucket::Hour),
                timezone: Some("UTC".to_owned()),
                group_by: Some(vec![AiUsageRollupDimension::Source]),
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: Some(AiUsageSourceFilter::All),
                max_buckets: None,
            })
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
            &exported,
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
            AiUsageRollupQuery::try_from(AiUsageRollupQueryInput {
                created_from: legacy_ts - 3600,
                created_to: legacy_ts + 3600,
                time_bucket: None,
                timezone: Some("UTC".to_owned()),
                group_by: None,
                provider_kind: None,
                harness_kind: None,
                provider_instance_id: None,
                provider_model: None,
                principal_subject: None,
                source: Some(AiUsageSourceFilter::All),
                max_buckets: None,
            })
            .unwrap(),
        )
        .await
        .expect("restored 0.90.0 rollup should succeed");
    assert_eq!(after_restore.totals, rollup.totals);
    assert_eq!(after_restore.distinct_session_count, 2);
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
