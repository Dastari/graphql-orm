use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule, TransactionMode};
use graphql_orm::prelude::{Database, SqliteBackend};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::support::{derived_uuid, source_hash};
use super::{AiUiIntentDeliveryLimits, OrmAiUiIntentDeliveryService};
use crate::orm_runs::{
    PreparedProviderBlock, PreparedProviderOutput, final_output_checkpoint_hash,
};
use crate::orm_support::content_context;
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiInboxEventRecord, AiRunRecord,
    AiSessionEventRecord, AiSessionRecord, CreateAiBudgetReservationRecordInput,
    CreateAiRunRecordInput, CreateAiSessionRecordInput,
};
use crate::{
    AiAccessDecision, AiAccessPolicy, AiBudgetReservationId, AiContentProtectionMode,
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiProviderCallResult, AiRunLease, AiScope, AiSessionAction, AiUiIntentCatalog,
    AiUiIntentDeliveryService, AiUiIntentTypeBinding, AiUiIntentTypeDescriptor,
    DatabaseManagedContentProtector, OrmAiRunService, ProtectedContentEnvelope,
};

#[derive(Clone)]
struct Resolver {
    principal: AuthPrincipal,
    now: OffsetDateTime,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.now)
    }
}

struct Allow;

#[async_trait]
impl AiAccessPolicy for Allow {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("ui_intent_test", "ui-intent-test-v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: crate::AiSessionId,
        _action: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("ui_intent_test", "ui-intent-test-v1")
    }
}

struct Protection(AiScope);

#[async_trait]
impl AiContentProtectionPolicyResolver for Protection {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        if scope != &self.0 {
            return Err(AiError::Forbidden);
        }
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

struct Fixture {
    database: Database<SqliteBackend>,
    run_service: OrmAiRunService,
    delivery: OrmAiUiIntentDeliveryService,
    binding: AiUiIntentTypeBinding,
    principal: AuthPrincipal,
    scope: AiScope,
    now: OffsetDateTime,
}

async fn fixture() -> Fixture {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-ui-intent-delivery-test-v1",
            "AI UI intent delivery test",
            module.entities(),
        )
        .await
        .expect("AI schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed timestamp should be valid");
    let principal = AuthPrincipal::User(AuthUser {
        user_id: "ui-intent-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: Vec::new(),
        scopes: Vec::new(),
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("tenant-ui-intent".to_owned()),
            ..AccessTokenMetadata::default()
        },
    });
    let scope = AiScope::new("tenant", "tenant-ui-intent").with_tenant_id("tenant-ui-intent");
    let clock = Arc::new(FixedClock::new(now));
    let run_service = OrmAiRunService::new(
        database.clone(),
        clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("run limits should validate"),
    );
    let descriptor = AiUiIntentTypeDescriptor::new(
        "application.record.focus.v1",
        "1",
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"recordId": {"type": "string", "maxLength": 128}},
            "required": ["recordId"],
            "additionalProperties": false
        }),
    )
    .expect("UI intent descriptor should validate");
    let binding = descriptor.binding();
    let mut catalog = AiUiIntentCatalog::new();
    catalog
        .register(descriptor)
        .expect("UI intent descriptor should register");
    let delivery = OrmAiUiIntentDeliveryService::new(
        run_service.clone(),
        Arc::new(Resolver {
            principal: principal.clone(),
            now,
        }),
        Arc::new(Allow),
        Arc::new(Protection(scope.clone())),
        Arc::new(DatabaseManagedContentProtector),
        Arc::new(catalog),
        clock,
        AiUiIntentDeliveryLimits::default(),
    );
    Fixture {
        database,
        run_service,
        delivery,
        binding,
        principal,
        scope,
        now,
    }
}

async fn seed_running(fixture: &Fixture) -> (AiRunLease, AiBudgetReservationId) {
    let session_id = crate::AiSessionId::new();
    let run_id = crate::AiRunId::new();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            tenant_id: fixture.scope.tenant_id.clone(),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            title: "UI intent delivery test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: fixture.now.unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("test session should insert");
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(fixture.principal.reference())
                .expect("principal reference should serialize"),
            state: "queued".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: Some(fixture.now.unix_timestamp()),
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("test run should insert");
    let claimed = fixture
        .run_service
        .claim_next("ui-intent-worker")
        .await
        .expect("claim should succeed")
        .expect("test run should be claimable");
    let lease = fixture
        .run_service
        .start(&claimed)
        .await
        .expect("test run should start");
    let reservation = AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: json!([]),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            principal_kind: "user".to_owned(),
            principal_subject: fixture.principal.subject().to_owned(),
            session_id: lease.session_id().0,
            run_id: lease.run_id().0,
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: "openai".to_owned(),
            provider_model: "ui-intent-test-model".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "ui-intent-test-pricing-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 0,
            reserved_runs: 1,
            actual_input_tokens: Some(1),
            actual_cached_input_tokens: Some(0),
            actual_output_tokens: Some(1),
            actual_tool_units: Some(0),
            actual_image_units: Some(0),
            actual_cost_microunits: Some(0),
            actual_runs: Some(1),
            idempotency_key: format!("ui-intent:{}", lease.attempt_id()),
            state: "committed".to_owned(),
            expires_at: (fixture.now + Duration::minutes(5)).unix_timestamp(),
            reconciled_at: Some(fixture.now.unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("committed budget proof should insert");
    (lease, AiBudgetReservationId(reservation.id))
}

fn envelope(binding: &AiUiIntentTypeBinding) -> serde_json::Value {
    json!({
        "formatVersion": 1,
        "intentType": binding.intent_type.as_str(),
        "payload": {"recordId": "record-54"}
    })
}

async fn persist_assistant_output(
    fixture: &Fixture,
    lease: &AiRunLease,
    reservation_id: AiBudgetReservationId,
) -> AiRunLease {
    let message_id = Uuid::new_v4();
    fixture
        .run_service
        .append_provider_output(
            lease,
            PreparedProviderOutput {
                message_id,
                event_id: Uuid::new_v4(),
                inbox_event_id: Uuid::new_v4(),
                provider_kind: "openai".to_owned(),
                provider_model: "ui-intent-test-model".to_owned(),
                protected_preview: json!({"protection": "database_managed", "value": {}}),
                protected_event: json!({"protection": "database_managed", "value": {}}),
                protected_inbox_event: json!({
                    "protection": "database_managed",
                    "value": {}
                }),
                blocks: vec![PreparedProviderBlock {
                    id: Uuid::new_v4(),
                    kind: "text".to_owned(),
                    protected_content: json!({
                        "protection": "database_managed",
                        "value": "provider envelope"
                    }),
                    byte_count: 17,
                    line_count: 1,
                }],
                correlation_id: reservation_id.0.to_string(),
                provider_response_id: Some("ui-intent-response".to_owned()),
                retained_response_profile: None,
                budget_reservation_id: reservation_id.0,
                checkpoint_hash: final_output_checkpoint_hash(
                    lease.run_id(),
                    lease.attempt_id(),
                    lease.lease_generation(),
                    message_id,
                    Some("ui-intent-response"),
                    reservation_id.0,
                ),
                expected_owner_principal_kind: "user".to_owned(),
                expected_owner_subject: fixture.principal.subject().to_owned(),
                expected_scope_kind: fixture.scope.kind.clone(),
                expected_scope_id: fixture.scope.id.clone(),
                expected_tenant_id: fixture.scope.tenant_id.clone(),
            },
        )
        .await
        .expect("assistant output checkpoint should persist")
}

#[tokio::test]
async fn exact_provider_suggestion_is_protected_fenced_and_idempotent() {
    let fixture = fixture().await;
    let (started, reservation_id) = seed_running(&fixture).await;
    let lease = persist_assistant_output(&fixture, &started, reservation_id).await;
    let result = AiProviderCallResult::test_ui_intent_result(
        &lease,
        reservation_id,
        envelope(&fixture.binding),
    );
    let persisted = fixture
        .delivery
        .persist_provider_suggestion(&lease, &result, &fixture.binding)
        .await
        .expect("exact validated suggestion should persist");
    assert_eq!(persisted.event_sequence(), 2);
    assert_eq!(persisted.intent().payload, json!({"recordId": "record-54"}));
    let event_id = persisted.intent().id;
    let renewed_row_version = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist")
        .row_version;

    let replayed = fixture
        .delivery
        .persist_provider_suggestion(&lease, &result, &fixture.binding)
        .await
        .expect("exact replay should resolve idempotently");
    assert_eq!(replayed.intent().id, event_id);
    assert_eq!(replayed.event_sequence(), 2);
    assert_eq!(
        AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
            .await
            .expect("run lookup should succeed")
            .expect("run should exist")
            .row_version,
        renewed_row_version,
        "idempotent replay must not rotate the fence again"
    );

    let event = AiSessionEventRecord::find_by_id(&fixture.database, &event_id)
        .await
        .expect("event lookup should succeed")
        .expect("session event should exist");
    assert_eq!(event.event_type, "ui_intent_suggested");
    let protected: ProtectedContentEnvelope = serde_json::from_value(event.protected_payload)
        .expect("protected event envelope should decode");
    let opened = DatabaseManagedContentProtector
        .open(
            &AiContentProtectionPolicy {
                scope: fixture.scope.clone(),
                mode: AiContentProtectionMode::DatabaseManaged,
                key_policy_reference: None,
                version: 1,
                ready: true,
            },
            &content_context(
                "graphql_orm_ai_session_events",
                event_id,
                "protected_payload",
                &fixture.scope,
            ),
            &protected,
        )
        .await
        .expect("exact protected event should open");
    assert_eq!(opened["intentType"], fixture.binding.intent_type.as_str());
    assert_eq!(opened["payload"], json!({"recordId": "record-54"}));
    assert!(opened.get("route").is_none());
    assert!(opened.get("url").is_none());

    let source = source_hash(
        &lease,
        &result,
        &fixture.binding,
        &json!({"recordId": "record-54"}),
    )
    .expect("source hash should compute");
    let inbox_id = derived_uuid(b"graphql-orm-ai/ui-intent/inbox/v1\0", &source);
    let inbox = AiInboxEventRecord::find_by_id(&fixture.database, &inbox_id)
        .await
        .expect("inbox lookup should succeed")
        .expect("inbox event should exist");
    assert_eq!(inbox.event_type, "ui_intent_suggested");
    assert_eq!(inbox.session_id, Some(lease.session_id().0));
    let audits = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(8)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("audit query should succeed");
    assert_eq!(
        audits
            .iter()
            .filter(|event| event.action == "ai.ui_intent.persist")
            .count(),
        1
    );
}

#[tokio::test]
async fn stale_binding_invalid_shape_and_missing_budget_fail_closed() {
    let fixture = fixture().await;
    let (started, reservation_id) = seed_running(&fixture).await;
    let before_output = AiProviderCallResult::test_ui_intent_result(
        &started,
        reservation_id,
        envelope(&fixture.binding),
    );
    assert!(matches!(
        fixture
            .delivery
            .persist_provider_suggestion(&started, &before_output, &fixture.binding)
            .await,
        Err(AiError::Conflict)
    ));
    let lease = persist_assistant_output(&fixture, &started, reservation_id).await;
    let mut stale_binding = fixture.binding.clone();
    stale_binding.descriptor_fingerprint = "0".repeat(64);
    let exact_result = AiProviderCallResult::test_ui_intent_result(
        &lease,
        reservation_id,
        envelope(&fixture.binding),
    );
    assert!(matches!(
        fixture
            .delivery
            .persist_provider_suggestion(&lease, &exact_result, &stale_binding)
            .await,
        Err(AiError::Conflict)
    ));

    let invalid_result = AiProviderCallResult::test_ui_intent_result(
        &lease,
        reservation_id,
        json!({
            "formatVersion": 1,
            "intentType": fixture.binding.intent_type.as_str(),
            "payload": {"recordId": "record-54"},
            "route": "/records/54"
        }),
    );
    assert!(matches!(
        fixture
            .delivery
            .persist_provider_suggestion(&lease, &invalid_result, &fixture.binding)
            .await,
        Err(AiError::InvalidInput(_))
    ));

    let missing_budget = AiProviderCallResult::test_ui_intent_result(
        &lease,
        AiBudgetReservationId::new(),
        envelope(&fixture.binding),
    );
    assert!(matches!(
        fixture
            .delivery
            .persist_provider_suggestion(&lease, &missing_budget, &fixture.binding)
            .await,
        Err(AiError::Conflict)
    ));
    let session = AiSessionRecord::find_by_id(&fixture.database, &lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    assert_eq!(session.stream_head, 1);
}
