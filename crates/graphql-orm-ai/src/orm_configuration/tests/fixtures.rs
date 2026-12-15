//! Shared test fixtures and helpers for budget reclamation configuration tests.

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, FixedClock, MfaAcceptance,
    RecentMfaPolicy, ResolvedPrincipal, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::prelude::{Database, SqliteBackend};
use secrecy::SecretString;
use time::Duration;
use uuid::Uuid;

use super::super::{AiBudgetReclamationLimits, OrmAiConfigurationService, scope_key};
use crate::orm_budget::{AiBudgetServiceLimits, OrmAiBudgetService};
use crate::persistence::{
    AiAuditEventRecord, AiBudgetPolicyRecord, AiBudgetReservationRecord, AiRunRecord,
    AiSessionRecord, AiUsageEntryRecord, CreateAiBudgetPolicyRecordInput,
    CreateAiBudgetReservationRecordInput, CreateAiRunRecordInput, CreateAiSessionRecordInput,
    UpdateAiBudgetReservationRecordInput, UpdateAiRunRecordInput,
};
use crate::{
    AiBudgetAmounts, AiBudgetReconciliation, AiBudgetReconciliationOutcome,
    AiBudgetReservationRequest, AiBudgetService, AiConfigurationAccessPolicy,
    AiConfigurationAction, AiProviderEndpointPolicy, AiProviderKindInput, AiRunId, AiScope,
    AiSecretStore, AiSessionId, ModelReasoningEffort, ProviderKind, SecretRef,
};

pub(super) const TENANT: &str = "tenant-1";
const SUBJECT: &str = "budget-admin";
pub(super) const RESERVED_INPUT_TOKENS: u64 = 100;

pub(super) struct DenyConfiguration;

#[async_trait]
impl AiConfigurationAccessPolicy for DenyConfiguration {
    async fn can_configure(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiConfigurationAction,
    ) -> bool {
        false
    }
}

pub(super) struct AllowConfiguration;

#[async_trait]
impl AiConfigurationAccessPolicy for AllowConfiguration {
    async fn can_configure(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiConfigurationAction,
    ) -> bool {
        true
    }
}

struct RejectEndpoints;

impl AiProviderEndpointPolicy for RejectEndpoints {
    fn authorize_endpoint(
        &self,
        _provider_kind: AiProviderKindInput,
        _normalized_url: &str,
    ) -> bool {
        false
    }
}

#[derive(Default)]
struct UnusedSecretStore;

#[async_trait]
impl AiSecretStore for UnusedSecretStore {
    async fn resolve(&self, _reference: &SecretRef) -> Result<SecretString, crate::SecretError> {
        Err(crate::SecretError::Unavailable)
    }

    async fn put(
        &self,
        _reference: Option<&SecretRef>,
        _value: SecretString,
    ) -> Result<SecretRef, crate::SecretError> {
        Err(crate::SecretError::Unavailable)
    }

    async fn delete(&self, _reference: &SecretRef) -> Result<(), crate::SecretError> {
        Ok(())
    }
}

pub(super) fn scope() -> AiScope {
    AiScope::new("tenant", TENANT).with_tenant_id(TENANT)
}

pub(super) fn scope_input() -> crate::AiScopeInput {
    crate::AiScopeInput {
        kind: "tenant".to_owned(),
        id: TENANT.to_owned(),
        tenant_id: Some(TENANT.to_owned()),
    }
}

pub(super) fn admin_principal(now: time::OffsetDateTime) -> AuthPrincipal {
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:test:loa:2".to_owned()),
        Some("test".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("test assurance should validate");
    AuthPrincipal::from(
        AuthUser::new(SUBJECT.to_owned(), Uuid::new_v4())
            .with_roles(vec!["admin".to_owned()])
            .with_session(SessionContext::default().with_assurance(assurance))
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                auth_time: Some(now.unix_timestamp()),
                amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                acr: Some("urn:test:loa:2".to_owned()),
                tenant_id: Some(TENANT.to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

pub(super) fn stale_mfa_principal() -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(SUBJECT.to_owned(), Uuid::new_v4())
            .with_roles(vec!["admin".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some(TENANT.to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

pub(super) fn configuration_service(
    database: Database<SqliteBackend>,
    access_policy: Arc<dyn AiConfigurationAccessPolicy>,
    now: time::OffsetDateTime,
    reclamation: bool,
) -> OrmAiConfigurationService {
    let service = OrmAiConfigurationService::new(
        database,
        access_policy,
        Arc::new(RejectEndpoints),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:test:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        Arc::new(FixedClock::new(now)),
        Arc::new(UnusedSecretStore),
    );
    if reclamation {
        service.with_budget_reservation_reclamation(
            AiBudgetReclamationLimits::new(Duration::hours(1), 200)
                .expect("reclamation limits should validate"),
        )
    } else {
        service
    }
}

/// Seeds a policy, session, running run, and one `uncertain` reservation
/// created through the real budget service and marked uncertain through the
/// real transport-boundary reconciliation.
pub(super) async fn stranded_reservation_fixture()
-> (Database<SqliteBackend>, time::OffsetDateTime, Uuid) {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-budget-reclaim-test-v1",
            "AI budget reclamation test",
            module.entities(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;

    let now = time::OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed test timestamp should be valid");
    AiBudgetPolicyRecord::insert(
        &database,
        CreateAiBudgetPolicyRecordInput {
            id: uuid::Uuid::new_v4(),
            provisioned_by: None,
            scope_key: scope_key(&scope()),
            scope_kind: "tenant".to_owned(),
            scope_id: TENANT.to_owned(),
            tenant_id: Some(TENANT.to_owned()),
            principal_kind: None,
            principal_subject: None,
            interval_kind: "month".to_owned(),
            maximum_input_tokens: Some(1_000),
            maximum_output_tokens: Some(1_000),
            maximum_tool_units: Some(100),
            maximum_image_units: Some(100),
            maximum_cost_microunits: Some(10_000),
            maximum_runs: Some(100),
            enabled: true,
        },
    )
    .await
    .expect("budget policy should seed");

    let principal = admin_principal(now);
    let resolved = ResolvedPrincipal::new(principal.reference(), principal.clone(), now)
        .expect("fresh principal should resolve");
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = Uuid::new_v4();
    AiSessionRecord::insert(
        &database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: SUBJECT.to_owned(),
            tenant_id: Some(TENANT.to_owned()),
            scope_kind: "tenant".to_owned(),
            scope_id: TENANT.to_owned(),
            title: "Budget reclamation".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: now.unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("session should seed");
    // A granted lease names the store's live epoch.
    let epoch = crate::orm_runtime_recovery::open_test_epoch(&database)
        .await
        .epoch_id();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: Some(epoch),
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(resolved.reference())
                .expect("principal reference should serialize"),
            state: "running".to_owned(),
            attempt_id: Some(attempt_id),
            lease_owner: Some("worker-test".to_owned()),
            lease_generation: 1,
            lease_expires_at: Some((now + Duration::minutes(4)).unix_timestamp()),
            lease_heartbeat_at: Some(now.unix_timestamp()),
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
    .expect("running run should seed");

    let budget = OrmAiBudgetService::new(
        database.clone(),
        Arc::new(FixedClock::new(now)),
        AiBudgetServiceLimits::new(
            AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                tool_units: 100,
                image_units: 100,
                cost_microunits: 10_000,
                runs: 1,
            },
            Duration::minutes(5),
            Duration::seconds(30),
            16,
            8,
        )
        .expect("budget service limits should validate"),
    );
    let reservation = budget
        .reserve(
            &resolved,
            AiBudgetReservationRequest {
                scope: scope(),
                session_id,
                run_id,
                attempt_id,
                lease_generation: 1,
                provider_kind: ProviderKind::OpenAi,
                model: "test-model".to_owned(),
                reasoning_effort: ModelReasoningEffort::Unspecified,
                pricing_policy_version: "pricing-test-v1".to_owned(),
                estimate: AiBudgetAmounts {
                    input_tokens: RESERVED_INPUT_TOKENS,
                    output_tokens: 10,
                    tool_units: 0,
                    image_units: 0,
                    cost_microunits: 100,
                    runs: 1,
                },
                idempotency_key: "reclaim-test-1".to_owned(),
                expires_at: now + Duration::minutes(2),
            },
        )
        .await
        .expect("reservation should be granted");
    budget
        .reconcile(
            &resolved,
            AiBudgetReconciliation {
                reservation_id: reservation.id(),
                attempt_id,
                lease_generation: 1,
                actual: None,
                cached_input_tokens: None,
                outcome: AiBudgetReconciliationOutcome::MarkUncertain,
            },
        )
        .await
        .expect("transport boundary should mark the reservation uncertain");
    (database, now, reservation.id().0)
}

pub(super) async fn terminate_run(database: &Database<SqliteBackend>) {
    let run = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("run query should succeed")
        .into_iter()
        .next()
        .expect("one run was seeded");
    AiRunRecord::update_by_id(
        database,
        &run.id,
        UpdateAiRunRecordInput {
            state: Some("recovery_required".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("provider_turn_uncertain".to_owned())),
            ..Default::default()
        },
    )
    .await
    .expect("run should reach a terminal state");
}

pub(super) async fn make_run_terminal_without_releasing_lease(database: &Database<SqliteBackend>) {
    let run = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("run query should succeed")
        .into_iter()
        .next()
        .expect("one run was seeded");
    AiRunRecord::update_by_id(
        database,
        &run.id,
        UpdateAiRunRecordInput {
            state: Some("recovery_required".to_owned()),
            error_code: Some(Some("provider_turn_uncertain".to_owned())),
            ..Default::default()
        },
    )
    .await
    .expect("test should create inconsistent terminal lease evidence");
}

pub(super) async fn expire_reservation(
    database: &Database<SqliteBackend>,
    reservation_id: Uuid,
    expires_at: i64,
) {
    AiBudgetReservationRecord::update_by_id(
        database,
        &reservation_id,
        UpdateAiBudgetReservationRecordInput {
            expires_at: Some(expires_at),
            ..Default::default()
        },
    )
    .await
    .expect("reservation expiry should rewind");
}

pub(super) async fn usage_entries(database: &Database<SqliteBackend>) -> Vec<AiUsageEntryRecord> {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiUsageEntryRecord>()
                    .limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("usage query should succeed")
}

pub(super) async fn audit_actions(database: &Database<SqliteBackend>) -> Vec<String> {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(20)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("audit query should succeed")
        .into_iter()
        .map(|record| record.action)
        .collect()
}

pub(super) async fn seed_other_tenant_reservation(database: &Database<SqliteBackend>) -> Uuid {
    let original = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetReservationRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("reservation query should succeed")
        .into_iter()
        .next()
        .expect("one reservation was seeded");
    let inserted = AiBudgetReservationRecord::insert(
        database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: original.budget_counter_ids,
            scope_kind: original.scope_kind,
            scope_id: original.scope_id,
            tenant_id: Some("other-tenant".to_owned()),
            principal_kind: original.principal_kind,
            principal_subject: "other-user".to_owned(),
            session_id: original.session_id,
            run_id: original.run_id,
            attempt_id: original.attempt_id,
            lease_generation: original.lease_generation,
            provider_kind: original.provider_kind,
            provider_model: original.provider_model,
            reasoning_effort: original.reasoning_effort,
            pricing_policy_version: original.pricing_policy_version,
            reserved_input_tokens: original.reserved_input_tokens,
            reserved_output_tokens: original.reserved_output_tokens,
            reserved_tool_units: original.reserved_tool_units,
            reserved_image_units: original.reserved_image_units,
            reserved_cost_microunits: original.reserved_cost_microunits,
            reserved_runs: original.reserved_runs,
            actual_input_tokens: original.actual_input_tokens,
            actual_cached_input_tokens: original.actual_cached_input_tokens,
            actual_output_tokens: original.actual_output_tokens,
            actual_tool_units: original.actual_tool_units,
            actual_image_units: original.actual_image_units,
            actual_cost_microunits: original.actual_cost_microunits,
            actual_runs: original.actual_runs,
            idempotency_key: "other-tenant-reservation".to_owned(),
            state: original.state,
            expires_at: original.expires_at,
            reconciled_at: original.reconciled_at,
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("other-tenant reservation should seed");
    inserted.id
}
