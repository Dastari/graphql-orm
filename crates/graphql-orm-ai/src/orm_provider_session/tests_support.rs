//! Shared test fixtures and helpers for `orm_provider_session` unit tests.

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::record::{
    AiProviderSessionBindingRecord, CreateAiProviderSessionBindingRecordInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::service::OrmAiProviderSessionService;
use super::validation::claim_from_record;
use crate::AiOrmBackend;
use crate::migrated_test_database::{TestServer, migrated_test_database};
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiMessageRecord, AiRunCheckpointRecord,
    AiRunRecord, AiRunStepRecord, AiSessionRecord, AiToolCallRecord,
};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiError,
    AiProviderCallResult, AiProviderSessionCursor, AiProviderSessionDescriptor,
    AiProviderSessionLimits, AiProviderSessionParkedWait, AiProviderSessionState,
    AiProviderSessionWaitIdentity, AiProviderSessionWaitParkRequest, AiRunId, AiRunLease,
    AiRunState, AiScope, AiSessionAction, AiSessionId, ai_scope_key,
};

pub(super) struct TestAccess;

#[async_trait]
impl AiAccessPolicy for TestAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("parked-wait-test", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _action: AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("parked-wait-test", "v1")
    }
}

pub(super) struct TestProtection;

#[async_trait]
impl AiContentProtectionPolicyResolver for TestProtection {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        Ok(AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: crate::AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) struct TestPrincipalResolver {
    pub(super) principal: AuthPrincipal,
    pub(super) clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for TestPrincipalResolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        if reference != &self.principal.reference() {
            return Err(agql_auth::AuthError::Forbidden);
        }
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

pub(super) struct ParkFixture {
    /// Nothing for a further session in the database of another fixture.
    pub(super) _server: Option<TestServer>,
    pub(super) principal: AuthPrincipal,
    pub(super) service: Arc<OrmAiProviderSessionService>,
    pub(super) database: Database<AiOrmBackend>,
    pub(super) clock: Arc<FixedClock>,
    pub(super) lease: AiRunLease,
    pub(super) request: AiProviderSessionWaitParkRequest,
    pub(super) approval_id: crate::AiApprovalId,
    pub(super) source_checkpoint: AiRunCheckpointRecord,
    pub(super) binding_id: Uuid,
}

pub(super) async fn parked_wait_fixture() -> ParkFixture {
    let (database, server) = migrated_test_database().await;
    let mut fixture = parked_wait_fixture_on(database).await;
    fixture._server = Some(server);
    fixture
}

/// The same for one more session in an existing database.
pub(super) async fn parked_wait_fixture_on(database: Database<AiOrmBackend>) -> ParkFixture {
    let test_epoch = crate::orm_runtime_recovery::open_test_epoch(&database)
        .await
        .epoch_id();
    let now = OffsetDateTime::now_utc();
    let clock = Arc::new(FixedClock::new(now));
    let principal = AuthPrincipal::from(
        AuthUser::new("parked-wait-owner".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("parked-wait-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    let scope =
        AiScope::new("workspace", "parked-wait-workspace").with_tenant_id("parked-wait-tenant");
    let service = Arc::new(
        OrmAiProviderSessionService::new(
            database.clone(),
            Arc::new(TestAccess),
            Arc::new(TestProtection),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(TestPrincipalResolver {
                principal: principal.clone(),
                clock: clock.clone(),
            }),
            clock.clone(),
            AiProviderSessionLimits::default(),
            Duration::minutes(5),
        )
        .expect("provider-session service should construct"),
    );
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let input_message_id = Uuid::new_v4();
    let attempt_id = Uuid::new_v4();
    let source_checkpoint_id = Uuid::new_v4();
    let protected_source = serde_json::json!({"protected": true});
    AiSessionRecord::insert(
        &database,
        crate::persistence::CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: principal.subject().to_owned(),
            tenant_id: scope.tenant_id.clone(),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            title: "Parked wait test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 1,
            last_activity_at: now.unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("session should insert");
    AiMessageRecord::insert(
        &database,
        crate::persistence::CreateAiMessageRecordInput {
            id: input_message_id,
            session_id: session_id.0,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some(principal.subject().to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("1".repeat(64)),
            run_id: Some(run_id.0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(now.unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .expect("input message should insert");
    AiRunRecord::insert(
        &database,
        crate::persistence::CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: Some(test_epoch),
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id,
            principal_reference: serde_json::to_value(principal.reference())
                .expect("principal reference should serialize"),
            state: AiRunState::Running.as_str().to_owned(),
            attempt_id: Some(attempt_id),
            lease_owner: Some("parked-source-worker".to_owned()),
            lease_generation: 1,
            lease_expires_at: Some((now + Duration::minutes(5)).unix_timestamp()),
            lease_heartbeat_at: Some(now.unix_timestamp()),
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: Some(source_checkpoint_id),
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .expect("run should insert");
    let budget = AiBudgetReservationRecord::insert(
        &database,
        crate::persistence::CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            tenant_id: scope.tenant_id.clone(),
            principal_kind: "user".to_owned(),
            principal_subject: principal.subject().to_owned(),
            session_id: session_id.0,
            run_id: run_id.0,
            attempt_id,
            lease_generation: 1,
            provider_kind: "openai".to_owned(),
            provider_model: "coordinator-test-model".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "parked-test-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 1,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: Some(1),
            actual_cached_input_tokens: Some(0),
            actual_output_tokens: Some(1),
            actual_tool_units: Some(1),
            actual_image_units: Some(0),
            actual_cost_microunits: Some(1),
            actual_runs: Some(1),
            idempotency_key: format!("parked-provider-turn-{run_id:?}"),
            state: "committed".to_owned(),
            expires_at: (now + Duration::hours(1)).unix_timestamp(),
            reconciled_at: Some(now.unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("committed parked-turn budget should insert");
    let budget_id = budget.id;
    let source_checkpoint_hash = crate::orm_runs::coordinator_checkpoint_hash(
        run_id,
        attempt_id,
        1,
        source_checkpoint_id,
        "provider_turn_persisted",
        "openai",
        "coordinator-test-model",
        Some("parked-response"),
        budget_id,
        &protected_source,
    )
    .expect("source checkpoint hash should construct");
    let source_checkpoint = AiRunCheckpointRecord::insert(
        &database,
        crate::persistence::CreateAiRunCheckpointRecordInput {
            id: source_checkpoint_id,
            run_id: run_id.0,
            attempt_id,
            lease_generation: 1,
            checkpoint_kind: "provider_turn_persisted".to_owned(),
            provider_response_id: Some("parked-response".to_owned()),
            budget_reservation_id: Some(budget_id),
            assistant_message_id: None,
            protected_state: Some(protected_source),
            checkpoint_hash: source_checkpoint_hash.clone(),
        },
    )
    .await
    .expect("source checkpoint should insert");
    let run = AiRunRecord::find_by_id(&database, &run_id.0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    let lease =
        crate::orm_runs::lease_from_record(&run).expect("seeded running lease should validate");
    let descriptor = AiProviderSessionDescriptor::new(
        crate::ProviderKind::OpenAi,
        "parked-wait-profile",
        "coordinator-test-model",
        "a".repeat(64),
        "responses/v1",
        "b".repeat(64),
    )
    .expect("descriptor should validate");
    let binding_id = Uuid::new_v4();
    let policy = TestProtection
        .resolve(&principal, &scope)
        .await
        .expect("test policy should resolve");
    let (protected_cursor, cursor_kind, cursor_fingerprint) = service
        .protect_cursor(
            binding_id,
            session_id,
            "user",
            principal.subject(),
            &scope,
            &policy,
            &descriptor,
            AiProviderSessionCursor::new("test.thread", "parked-thread")
                .expect("cursor should validate"),
        )
        .await
        .expect("cursor should protect");
    let record = AiProviderSessionBindingRecord::insert(
        &database,
        CreateAiProviderSessionBindingRecordInput {
            id: binding_id,
            session_id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: principal.subject().to_owned(),
            principal_reference: serde_json::to_value(principal.reference())
                .expect("principal reference should serialize"),
            scope_key: ai_scope_key(&scope),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            tenant_id: scope.tenant_id.clone(),
            provider_kind: "open_ai".to_owned(),
            provider_profile_id: "parked-wait-profile".to_owned(),
            provider_model: "coordinator-test-model".to_owned(),
            registration_fingerprint: "a".repeat(64),
            protocol_version: "responses/v1".to_owned(),
            policy_fingerprint: "b".repeat(64),
            cursor_kind,
            cursor_fingerprint,
            installed_offering_fingerprint: None,
            protected_cursor: Some(protected_cursor),
            through_message_sequence: 0,
            transcript_fingerprint: "c".repeat(64),
            last_run_id: None,
            last_assistant_message_id: None,
            state: AiProviderSessionState::Claimed.as_str().to_owned(),
            claimed_run_id: Some(run_id.0),
            claimed_attempt_id: Some(attempt_id),
            claimed_run_lease_generation: Some(1),
            claim_owner: Some(lease.worker_id().to_owned()),
            claim_generation: 1,
            claim_expires_at: Some(lease.lease_expires_at().unix_timestamp()),
            parked_wait_kind: None,
            parked_wait_id: None,
            park_generation: 0,
            parked_source_checkpoint_id: None,
            parked_source_checkpoint_fingerprint: None,
            parked_checkpoint_id: None,
            parked_checkpoint_fingerprint: None,
            parked_continuation_fingerprint: None,
            parked_confirmed_at: None,
            parked_expires_at: None,
            parked_reclaimed_at: None,
            provider_expires_at: None,
            idle_expires_at: (now + Duration::hours(1)).unix_timestamp(),
            absolute_expires_at: (now + Duration::hours(2)).unix_timestamp(),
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
    .expect("provider binding should insert");
    let claim =
        claim_from_record(&record, lease.principal_reference()).expect("claim should validate");
    let approval_id = crate::AiApprovalId::new();
    let result = AiProviderCallResult::test_result(
        &lease,
        None,
        "parked-response",
        vec![(
            "parked-call",
            "records.update",
            serde_json::json!({"id": 7}),
        )],
    )
    .test_with_provider_session_claim(claim.clone());
    let request = result
        .provider_session_wait_park_request(
            &lease,
            AiProviderSessionWaitIdentity::approval(approval_id),
            source_checkpoint_id,
            source_checkpoint_hash,
        )
        .expect("opaque request should construct");
    ParkFixture {
        _server: None,
        principal,
        service,
        database,
        clock,
        lease,
        request,
        approval_id,
        source_checkpoint,
        binding_id,
    }
}

pub(super) async fn persist_approval_wait_graph(
    fixture: &ParkFixture,
    parked: &AiProviderSessionParkedWait,
) -> Uuid {
    let now = fixture.clock.now();
    let tool_call_id = Uuid::new_v4();
    AiToolCallRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiToolCallRecordInput {
            id: tool_call_id,
            run_id: fixture.lease.run_id().0,
            provider_call_key: format!("parked-call-{tool_call_id}"),
            provider_call_id: "parked-call".to_owned(),
            provider_kind: Some("openai".to_owned()),
            provider_model: Some("coordinator-test-model".to_owned()),
            provider_response_id: fixture.source_checkpoint.provider_response_id.clone(),
            budget_reservation_id: fixture.source_checkpoint.budget_reservation_id,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "records.update".to_owned(),
            tool_fingerprint: "e".repeat(64),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: Some(serde_json::json!({"protected": true})),
            argument_hash: "f".repeat(64),
            protected_result: None,
            protected_result_source: None,
            payload_purged_at: None,
            risk: "high_impact".to_owned(),
            authorization_code: None,
            authorization_policy_version: None,
            authorization_state_digest: None,
            disclosure_schema_fingerprint: None,
            result_classification: None,
            result_egress_decision_id: None,
            result_egress_manifest_hash: None,
            application_audit_ref: None,
            approval_id: None,
            idempotency_key: Some(tool_call_id.to_string()),
            correlation_id: Some("parked-wait-correlation".to_owned()),
            causation_id: Some(fixture.source_checkpoint.id.to_string()),
            delegation_reference: None,
            lease_generation: fixture.lease.lease_generation(),
            state: "executing".to_owned(),
            completed_at: None,
        },
    )
    .await
    .expect("approval tool call should insert");
    AiRunStepRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiRunStepRecordInput {
            id: tool_call_id,
            run_id: fixture.lease.run_id().0,
            step_index: 0,
            step_kind: "application_tool".to_owned(),
            state: "running".to_owned(),
            lease_generation: fixture.lease.lease_generation(),
            started_at: Some(now.unix_timestamp()),
            finished_at: None,
            error_code: None,
        },
    )
    .await
    .expect("approval run step should insert");
    let parked_checkpoint_id = Uuid::new_v4();
    let protected_parked = serde_json::json!({
        "waitId": parked.wait().wait_id(),
        "continuationFingerprint": parked.continuation_fingerprint,
    });
    let budget_id = fixture
        .source_checkpoint
        .budget_reservation_id
        .expect("source budget should exist");
    let parked_checkpoint_hash = crate::orm_runs::coordinator_checkpoint_hash(
        fixture.lease.run_id(),
        fixture.lease.attempt_id(),
        fixture.lease.lease_generation(),
        parked_checkpoint_id,
        "approval_wait_parked",
        "openai",
        "coordinator-test-model",
        fixture.source_checkpoint.provider_response_id.as_deref(),
        budget_id,
        &protected_parked,
    )
    .expect("parked checkpoint hash should construct");
    let run_service = crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("test run limits should validate"),
    );
    let waiting_proof = run_service
        .request_approval(
            &fixture.lease,
            crate::orm_runs::PreparedApprovalRequest {
                id: fixture.approval_id.0,
                tool_call_id,
                principal_subject: "parked-wait-owner".to_owned(),
                principal_reference_fingerprint: "1".repeat(64),
                delegated_actor_subject: None,
                delegation_reference: None,
                argument_hash: "f".repeat(64),
                tool_fingerprint: "e".repeat(64),
                binding_hash: "2".repeat(64),
                execution_target_id: "local-graphql".to_owned(),
                target_schema_fingerprint: "3".repeat(64),
                operation_name: "UpdateRecord".to_owned(),
                operation_document_hash: "4".repeat(64),
                result_projection_fingerprint: "5".repeat(64),
                disclosure_schema_fingerprint: "6".repeat(64),
                policy_version: "approval-v1".to_owned(),
                authorization_state_digest: "7".repeat(64),
                protected_resource_bindings: serde_json::json!({"protected": true}),
                protected_action_preview: serde_json::json!({"protected": true}),
                action_preview_hash: "8".repeat(64),
                recent_mfa_required: false,
                expires_at: (now + Duration::minutes(10)).unix_timestamp(),
                event_id: Uuid::new_v4(),
                protected_event: serde_json::json!({"protected": true}),
                correlation_id: "parked-wait-correlation".to_owned(),
                expected_owner_principal_kind: "user".to_owned(),
                expected_owner_subject: "parked-wait-owner".to_owned(),
                expected_scope_kind: "workspace".to_owned(),
                expected_scope_id: "parked-wait-workspace".to_owned(),
                expected_tenant_id: Some("parked-wait-tenant".to_owned()),
                parked_provider_wait: Some(crate::orm_runs::PreparedApprovalProviderWait {
                    source_checkpoint_id: fixture.source_checkpoint.id,
                    source_checkpoint_fingerprint: fixture
                        .source_checkpoint
                        .checkpoint_hash
                        .clone(),
                    parked_checkpoint_id,
                    parked_checkpoint_fingerprint: parked_checkpoint_hash.clone(),
                    protected_parked_checkpoint: protected_parked,
                    provider_kind: "openai".to_owned(),
                    provider_model: "coordinator-test-model".to_owned(),
                    provider_response_id: fixture.source_checkpoint.provider_response_id.clone(),
                    budget_reservation_id: budget_id,
                }),
            },
        )
        .await
        .expect("real approval wait transaction should commit");
    assert_eq!(waiting_proof.state(), AiRunState::WaitingApproval);
    assert_eq!(
        waiting_proof.latest_checkpoint_id(),
        Some(parked_checkpoint_id)
    );
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("parked run lookup should succeed")
        .expect("parked run should exist");
    assert_eq!(run.state, "waiting_approval");
    assert!(run.attempt_id.is_none());
    assert!(run.lease_owner.is_none());
    assert!(run.lease_expires_at.is_none());
    assert_eq!(run.latest_checkpoint_id, Some(parked_checkpoint_id));
    assert_eq!(run.error_code.as_deref(), Some("approval_wait_parked"));
    tool_call_id
}

pub(super) fn park_run_service(fixture: &ParkFixture) -> crate::OrmAiRunService {
    crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
            .expect("test run limits should validate"),
    )
}

pub(super) async fn approve_parked_wait(fixture: &ParkFixture) {
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &fixture.approval_id.0,
        crate::persistence::UpdateAiApprovalRecordInput {
            state: Some("approved".to_owned()),
            approver_subject: Some(Some("parked-wait-owner".to_owned())),
            decided_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .expect("approval should persist");
}

/// Approves the wait, lets one worker claim it and lets that claim lapse.
pub(super) async fn let_approval_claim_lapse(fixture: &ParkFixture) -> crate::AiRunRecoveryReport {
    approve_parked_wait(fixture).await;
    let runs = park_run_service(fixture);
    runs.claim_next_approved("unlucky-worker")
        .await
        .expect("approval claim should succeed")
        .expect("approved parked wait should be claimable");
    fixture.clock.advance_seconds(5 * 60);
    runs.recover_expired_leases()
        .await
        .expect("recovery should succeed")
}

pub(super) async fn consume_approval_and_reclaim_lease(
    fixture: &ParkFixture,
    tool_call_id: Uuid,
) -> AiRunLease {
    let now = fixture.clock.now();
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
        .await
        .expect("approval lookup should succeed")
        .expect("approval should exist");
    assert!(matches!(
        AiApprovalRecord::compare_and_swap(
            &fixture.database,
            &approval.id,
            approval.row_version,
            crate::persistence::AiApprovalRecordWhereInput::default(),
            crate::persistence::UpdateAiApprovalRecordInput {
                state: Some("approved".to_owned()),
                approver_subject: Some(Some("parked-wait-owner".to_owned())),
                decided_at: Some(Some(now.unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .expect("approval consumption should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    let run_service = crate::OrmAiRunService::new(
        fixture.database.clone(),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::hours(1), 16, 2, 8)
            .expect("test run limits should validate"),
    );
    let approved = run_service
        .claim_next_approved("parked-resume-worker")
        .await
        .expect("fresh approval claim should succeed")
        .expect("approved parked wait should be claimable");
    assert_eq!(approved.approval_id().0, fixture.approval_id.0);
    assert_eq!(approved.tool_call_id().0, tool_call_id);
    assert!(approved.lease().lease_generation() > fixture.lease.lease_generation());
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
        .await
        .expect("claimed approval lookup should succeed")
        .expect("claimed approval should exist");
    assert_eq!(approval.state, "resume_claimed");
    assert!(matches!(
        AiApprovalRecord::compare_and_swap(
            &fixture.database,
            &approval.id,
            approval.row_version,
            crate::persistence::AiApprovalRecordWhereInput::default(),
            crate::persistence::UpdateAiApprovalRecordInput {
                state: Some("consumed".to_owned()),
                consumed_uses: Some(1),
                consumed_at: Some(Some(now.unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .expect("approval consumption should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id)
        .await
        .expect("call lookup should succeed")
        .expect("call should exist");
    assert!(matches!(
        AiToolCallRecord::compare_and_swap(
            &fixture.database,
            &call.id,
            call.row_version,
            crate::persistence::AiToolCallRecordWhereInput::default(),
            crate::persistence::UpdateAiToolCallRecordInput {
                state: Some("completed".to_owned()),
                completed_at: Some(Some(now.unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .expect("tool completion should persist"),
        ConditionalUpdateOutcome::Updated(_)
    ));
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist");
    let updated = AiRunRecord::compare_and_swap(
        &fixture.database,
        &run.id,
        run.row_version,
        crate::persistence::AiRunRecordWhereInput::default(),
        crate::persistence::UpdateAiRunRecordInput {
            state: Some(AiRunState::Running.as_str().to_owned()),
            lease_expires_at: Some(Some((now + Duration::minutes(5)).unix_timestamp())),
            lease_heartbeat_at: Some(Some(now.unix_timestamp())),
            latest_checkpoint_id: Some(None),
            error_code: Some(None),
            ..Default::default()
        },
    )
    .await
    .expect("fresh run claim should persist");
    let ConditionalUpdateOutcome::Updated(updated) = updated else {
        panic!("fresh run claim should win")
    };
    let fresh = crate::orm_runs::lease_from_record(&updated).expect("fresh lease should validate");
    assert_eq!(fresh.attempt_id(), approved.lease().attempt_id());
    fresh
}

pub(super) async fn update_binding(
    database: &Database<AiOrmBackend>,
    id: Uuid,
    update: UpdateAiProviderSessionBindingRecordInput,
) {
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiProviderSessionBindingRecord>(&id, update)
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("test binding update should commit");
}

/// A host entity policy that grants the repository surface only.
#[derive(Clone)]
pub(super) struct RepositoryOnlyHostPolicy;

impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RepositoryOnlyHostPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _context: Option<&'a async_graphql::Context<'_>>,
        _database: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: graphql_orm::graphql::orm::EntityAccessKind,
        surface: graphql_orm::graphql::orm::EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let allowed = surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}

/// The fixture's service, rebuilt on a handle that carries a host
/// entity policy.
pub(super) fn service_with_host_policy(fixture: &ParkFixture) -> Arc<OrmAiProviderSessionService> {
    let mut database = fixture.database.clone();
    database.set_entity_policy(RepositoryOnlyHostPolicy);
    service_on(fixture, database)
}

/// The fixture's service, rebuilt on another handle to its database.
pub(super) fn service_on(
    fixture: &ParkFixture,
    database: Database<AiOrmBackend>,
) -> Arc<OrmAiProviderSessionService> {
    service_with_limits(fixture, database, AiProviderSessionLimits::default())
}

/// [`service_on`] with other limits.
pub(super) fn service_with_limits(
    fixture: &ParkFixture,
    database: Database<AiOrmBackend>,
    limits: AiProviderSessionLimits,
) -> Arc<OrmAiProviderSessionService> {
    let principal = AuthPrincipal::from(
        AuthUser::new("parked-wait-owner".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("parked-wait-tenant".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    Arc::new(
        OrmAiProviderSessionService::new(
            database,
            Arc::new(TestAccess),
            Arc::new(TestProtection),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(TestPrincipalResolver {
                principal,
                clock: fixture.clock.clone(),
            }),
            fixture.clock.clone(),
            limits,
            Duration::minutes(5),
        )
        .expect("provider-session service should construct"),
    )
}

/// A copy of `template` as a fresh binding for another session.
pub(super) fn binding_like(
    template: &AiProviderSessionBindingRecord,
    id: Uuid,
    state: AiProviderSessionState,
) -> CreateAiProviderSessionBindingRecordInput {
    let template = template.clone();
    CreateAiProviderSessionBindingRecordInput {
        id,
        session_id: Uuid::new_v4(),
        owner_principal_kind: template.owner_principal_kind,
        owner_subject: template.owner_subject,
        principal_reference: template.principal_reference,
        scope_key: template.scope_key,
        scope_kind: template.scope_kind,
        scope_id: template.scope_id,
        tenant_id: template.tenant_id,
        provider_kind: template.provider_kind,
        provider_profile_id: template.provider_profile_id,
        provider_model: template.provider_model,
        registration_fingerprint: template.registration_fingerprint,
        protocol_version: template.protocol_version,
        policy_fingerprint: template.policy_fingerprint,
        cursor_kind: template.cursor_kind,
        cursor_fingerprint: template.cursor_fingerprint,
        installed_offering_fingerprint: None,
        protected_cursor: template.protected_cursor,
        through_message_sequence: 0,
        transcript_fingerprint: template.transcript_fingerprint,
        last_run_id: None,
        last_assistant_message_id: None,
        state: state.as_str().to_owned(),
        claimed_run_id: None,
        claimed_attempt_id: None,
        claimed_run_lease_generation: None,
        claim_owner: None,
        claim_generation: 1,
        claim_expires_at: None,
        parked_wait_kind: None,
        parked_wait_id: None,
        park_generation: 0,
        parked_source_checkpoint_id: None,
        parked_source_checkpoint_fingerprint: None,
        parked_checkpoint_id: None,
        parked_checkpoint_fingerprint: None,
        parked_continuation_fingerprint: None,
        parked_confirmed_at: None,
        parked_expires_at: None,
        parked_reclaimed_at: None,
        provider_expires_at: None,
        idle_expires_at: template.idle_expires_at,
        absolute_expires_at: template.absolute_expires_at,
        cleanup_owner: None,
        cleanup_generation: 0,
        cleanup_lease_expires_at: None,
        cleanup_retry_count: 0,
        cleanup_next_attempt_at: None,
        cleanup_reason_code: None,
        provider_absence_observed_at: None,
    }
}

/// A confirmed park of `run` that expires at `parked_expires_at`.
pub(super) fn confirmed_park(
    template: &AiProviderSessionBindingRecord,
    id: Uuid,
    run: &AiRunLease,
    parked_expires_at: i64,
) -> CreateAiProviderSessionBindingRecordInput {
    let mut input = binding_like(template, id, AiProviderSessionState::ParkedWait);
    input.claimed_run_id = Some(run.run_id().0);
    input.claimed_attempt_id = Some(run.attempt_id());
    input.claimed_run_lease_generation = Some(run.lease_generation());
    input.park_generation = 1;
    input.parked_wait_kind = Some("approval".to_owned());
    input.parked_wait_id = Some(Uuid::new_v4());
    input.parked_source_checkpoint_id = Some(Uuid::new_v4());
    input.parked_source_checkpoint_fingerprint = Some("1".repeat(64));
    input.parked_continuation_fingerprint = Some("2".repeat(64));
    input.parked_checkpoint_id = Some(Uuid::new_v4());
    input.parked_checkpoint_fingerprint = Some("3".repeat(64));
    input.parked_confirmed_at = Some(parked_expires_at - 600);
    input.parked_expires_at = Some(parked_expires_at);
    input
}
