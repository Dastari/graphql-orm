//! Shared SQLite test fixture and seeding helpers for `orm_budget` tests.

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, FixedClock, ResolvedPrincipal, SessionContext,
};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::prelude::{Database, SqliteBackend};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::super::{AiBudgetServiceLimits, OrmAiBudgetService};
use crate::orm_support::principal_identity;
use crate::persistence::{
    AiBudgetCounterRecord, AiBudgetPolicyRecord, AiRunRecord, AiSessionRecord, AiUsageEntryRecord,
    CreateAiBudgetPolicyRecordInput, CreateAiRunRecordInput, CreateAiSessionRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{
    AiBudgetAmounts, AiBudgetReservationRequest, AiRunId, AiScope, ModelReasoningEffort,
    ProviderKind,
};

pub(super) const TENANT: &str = "tenant-test";
pub(super) const SUBJECT: &str = "budget-user";

pub(super) struct Fixture {
    pub(super) service: OrmAiBudgetService,
    pub(super) database: Database<SqliteBackend>,
    pub(super) principal: ResolvedPrincipal,
    pub(super) now: OffsetDateTime,
}

pub(super) async fn fixture(maximum_input_tokens: i64) -> Fixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-budget-test-v1",
            "AI budget service test",
            module.entities(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply to in-memory SQLite");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;

    AiBudgetPolicyRecord::insert(
        &database,
        CreateAiBudgetPolicyRecordInput {
            id: uuid::Uuid::new_v4(),
            provisioned_by: None,
            scope_key: crate::ai_scope_key(&AiScope::new("tenant", TENANT)),
            scope_kind: "tenant".to_owned(),
            scope_id: TENANT.to_owned(),
            tenant_id: None,
            principal_kind: None,
            principal_subject: None,
            interval_kind: "day".to_owned(),
            maximum_input_tokens: Some(maximum_input_tokens),
            maximum_output_tokens: Some(1_000),
            maximum_tool_units: Some(100),
            maximum_image_units: Some(100),
            maximum_cost_microunits: Some(10_000),
            maximum_runs: Some(100),
            enabled: true,
        },
    )
    .await
    .expect("budget policy should seed through the generated repository");

    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed test timestamp should be valid");
    let principal = resolved_principal(now);
    let limits = AiBudgetServiceLimits::new(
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
    .expect("test deployment limits should validate");
    let service = OrmAiBudgetService::new(database.clone(), Arc::new(FixedClock::new(now)), limits);
    Fixture {
        service,
        database,
        principal,
        now,
    }
}

pub(super) fn resolved_principal(now: OffsetDateTime) -> ResolvedPrincipal {
    let principal = AuthPrincipal::from(
        AuthUser::new(SUBJECT.to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some(TENANT.to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    ResolvedPrincipal::new(principal.reference(), principal, now)
        .expect("matching fresh principal should resolve")
}

pub(super) async fn seed_running_run(
    database: &Database<SqliteBackend>,
    principal: &ResolvedPrincipal,
    now: OffsetDateTime,
) -> (crate::AiSessionId, AiRunId, Uuid) {
    let session_id = crate::AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = Uuid::new_v4();
    let (owner_principal_kind, owner_subject) = principal_identity(principal.principal());
    AiSessionRecord::insert(
        database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind,
            owner_subject: owner_subject.to_owned(),
            tenant_id: Some(TENANT.to_owned()),
            scope_kind: "tenant".to_owned(),
            scope_id: TENANT.to_owned(),
            title: "Budget test".to_owned(),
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
    .expect("budget test session should seed through the generated repository");
    // A granted lease names the store's live epoch.
    let epoch = crate::orm_runtime_recovery::open_test_epoch(database)
        .await
        .epoch_id();
    AiRunRecord::insert(
        database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: Some(epoch),
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(principal.reference())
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
    .expect("running test run should seed through the generated repository");
    (session_id, run_id, attempt_id)
}

pub(super) fn request(
    session_id: crate::AiSessionId,
    run_id: AiRunId,
    attempt_id: Uuid,
    input_tokens: u64,
    idempotency_key: &str,
    now: OffsetDateTime,
) -> AiBudgetReservationRequest {
    AiBudgetReservationRequest {
        scope: AiScope::new("tenant", TENANT).with_tenant_id(TENANT),
        session_id,
        run_id,
        attempt_id,
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAi,
        model: "test-model".to_owned(),
        reasoning_effort: ModelReasoningEffort::Unspecified,
        pricing_policy_version: "pricing-test-v1".to_owned(),
        estimate: AiBudgetAmounts {
            input_tokens,
            output_tokens: 10,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 100,
            runs: 1,
        },
        idempotency_key: idempotency_key.to_owned(),
        expires_at: now + Duration::minutes(2),
    }
}

pub(super) async fn only_counter(database: &Database<SqliteBackend>) -> AiBudgetCounterRecord {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                let counters = tx
                    .query::<AiBudgetCounterRecord>()
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if counters.len() != 1 {
                    return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                }
                Ok(counters
                    .into_iter()
                    .next()
                    .expect("one counter was checked"))
            })
        })
        .await
        .expect("counter query should succeed")
}

pub(super) async fn counter_count(database: &Database<SqliteBackend>) -> i64 {
    database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiBudgetCounterRecord>()
                    .count()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("counter count should succeed")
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

pub(super) async fn cancel_running_run(database: &Database<SqliteBackend>, run_id: AiRunId) {
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiRunRecord>(
                    &run_id.0,
                    UpdateAiRunRecordInput {
                        state: Some("cancelled".to_owned()),
                        lease_owner: Some(None),
                        lease_expires_at: Some(None),
                        lease_heartbeat_at: Some(None),
                        error_code: Some(Some("owner_cancelled".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("test cancellation should commit");
}
