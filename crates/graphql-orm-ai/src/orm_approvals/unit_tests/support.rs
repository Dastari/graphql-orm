use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, Clock as _,
    CurrentPrincipalResolver, FixedClock, MfaAcceptance, PrincipalReference, RecentMfaPolicy,
    ResolvedPrincipal, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::prelude::Database;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::hidden_rows_test_policy::HiddenRows;
use crate::migrated_test_database::{TestServer, migrated_test_database};
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedToolCallStart, coordinator_checkpoint_hash,
};
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiRunRecord, AiSessionRecord,
    CreateAiBudgetReservationRecordInput, CreateAiRunRecordInput, CreateAiSessionRecordInput,
};
use crate::{
    AiApprovalAccessPolicy, AiApprovalAction, AiApprovalBinding, AiApprovalDecision,
    AiApprovalResourceBinding, AiApprovalService as _, AiApprovalWaitPolicyContext,
    AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiCanonicalActionPreview, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape,
    AiError, AiOrmBackend, AiRequestedApproval, AiRunId, AiRunLease, AiRunServiceLimits, AiScope,
    AiSessionId, AiToolCallId, AiToolCatalog, AiToolDescriptor, AiToolOperationKind, AiToolRisk,
    DecideAiApprovalInput, GraphqlExecutionTargetId, GraphqlOperationContract,
    OrmAiApprovalService, OrmAiApprovalWaitReconciliationService, OrmAiRunService, ToolMaturity,
};

#[derive(Clone)]
pub(super) struct Resolver {
    pub(super) principal: AuthPrincipal,
    pub(super) clock: Arc<FixedClock>,
}

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(reference.clone(), self.principal.clone(), self.clock.now())
    }
}

struct AllowApprovals;

#[async_trait]
impl AiApprovalAccessPolicy for AllowApprovals {
    async fn can_access_approval(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _session_id: AiSessionId,
        _action: AiApprovalAction,
    ) -> bool {
        true
    }
}

pub(super) struct Protection(pub(super) AiScope);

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
            mode: crate::AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) struct WaitPolicy {
    pub(super) may_continue: bool,
}

#[async_trait]
impl AiApprovalWaitReconciliationPolicy for WaitPolicy {
    async fn evaluate_wait(
        &self,
        _principal: &AuthPrincipal,
        _context: &AiApprovalWaitPolicyContext,
    ) -> Result<AiApprovalWaitPolicyDecision, AiError> {
        if self.may_continue {
            AiApprovalWaitPolicyDecision::continue_waiting("wait-policy-v1")
        } else {
            AiApprovalWaitPolicyDecision::cancel("wait-policy-v1")
        }
    }
}

pub(super) struct Fixture {
    pub(super) _server: Option<TestServer>,
    pub(super) database: Database<AiOrmBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(super) approval_service: OrmAiApprovalService,
    pub(super) reconciliation_service: OrmAiApprovalWaitReconciliationService,
    pub(super) clock: Arc<FixedClock>,
    pub(super) principal: AuthPrincipal,
    pub(super) scope: AiScope,
    pub(super) now: OffsetDateTime,
    pub(super) operation: GraphqlOperationContract,
    pub(super) tool_fingerprint: String,
}

pub(super) async fn fixture() -> Fixture {
    fixture_with_wait_policy(true).await
}

pub(super) async fn fixture_with_wait_policy(may_continue: bool) -> Fixture {
    let (database, server) = migrated_test_database().await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let mut fixture = fixture_on(database, may_continue, None).await;
    fixture._server = Some(server);
    fixture
}

/// A fixture whose services read through `rows`, with an unfiltered
/// `database` for the assertions.
pub(super) async fn filtered_fixture(rows: &HiddenRows) -> Fixture {
    let (database, server) = migrated_test_database().await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let mut fixture = fixture_on(rows.guard(&database), true, None).await;
    fixture.database = database;
    fixture._server = Some(server);
    fixture
}

const STATIC_TOOL_SDL: &str = r#"
type Query { status: String }
type Mutation { applyReviewedChange(id: ID!): Record! }
type Record { id: ID! }
"#;

pub(super) async fn fixture_on(
    database: Database<AiOrmBackend>,
    may_continue: bool,
    principal: Option<AuthPrincipal>,
) -> Fixture {
    let now = OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed test timestamp should be valid");
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:test:loa:2".to_owned()),
        Some("test".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("test assurance should validate");
    let principal = principal.unwrap_or_else(|| {
        AuthPrincipal::from(
            AuthUser::new("approval-user".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("tenant-approval".to_owned()),
                    auth_time: Some(now.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:test:loa:2".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        )
    });
    let scope = AiScope::new("tenant", "tenant-approval").with_tenant_id("tenant-approval");
    let run_limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
        .expect("test run limits should validate");
    let clock = Arc::new(FixedClock::new(now));
    let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
    let disclosure = AiDisclosureSchema::new(
        "approval-result-v1",
        AiDisclosureShape::object(
            AiDisclosureRule::exportable(crate::DataClassification::Internal),
            [(
                "id".to_owned(),
                AiDisclosureShape::scalar(AiDisclosureRule::exportable(
                    crate::DataClassification::Internal,
                )),
            )],
        ),
    )
    .expect("test disclosure should validate");
    let document = "mutation ApplyReviewedChange($id: ID!) { applyReviewedChange(id: $id) { id } }";
    let operation = GraphqlOperationContract::new(
        GraphqlExecutionTargetId::parse("application-primary")
            .expect("logical target should parse"),
        crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
        "ApplyReviewedChange",
        document,
        "projection-v1",
        disclosure.fingerprint().to_owned(),
    )
    .expect("operation contract should validate");
    let descriptor = AiToolDescriptor::new(
        "application.change",
        "Apply one supervised reviewed change",
        AiToolOperationKind::Mutation,
        document,
        serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
            "additionalProperties": false
        }),
    )
    .expect("test tool descriptor should validate")
    .with_result_projection("projection-v1")
    .with_graphql_contract(operation.clone())
    .with_maturity(ToolMaturity::SupervisedWrite)
    .with_risk(AiToolRisk::HighImpact, crate::AiApprovalRule::OneShot);
    let tool_fingerprint = descriptor.fingerprint.clone();
    let mut tool_catalog = AiToolCatalog::new();
    tool_catalog
        .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
        .expect("supervised tool should register");
    let approval_service = OrmAiApprovalService::new(
        database.clone(),
        run_service.clone(),
        Arc::new(Resolver {
            principal: principal.clone(),
            clock: clock.clone(),
        }),
        Arc::new(AllowApprovals),
        Arc::new(tool_catalog),
        // Every fixture approval is HighImpact, so every decision needs
        // step-up; two hours covers the waits these tests simulate.
        RecentMfaPolicy {
            maximum_age: Duration::hours(2),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:test:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        Arc::new(Protection(scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
        clock.clone(),
    );
    let reconciliation_service = OrmAiApprovalWaitReconciliationService::new(
        database.clone(),
        run_service.clone(),
        Arc::new(Resolver {
            principal: principal.clone(),
            clock: clock.clone(),
        }),
        Arc::new(WaitPolicy { may_continue }),
        Arc::new(Protection(scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
        clock.clone(),
    )
    .with_limits(
        AiApprovalWaitReconciliationLimits::new(Duration::minutes(5), Duration::days(3_650), 16)
            .expect("test approval-wait limits should validate"),
    );
    Fixture {
        _server: None,
        database,
        run_service,
        approval_service,
        reconciliation_service,
        clock,
        principal,
        scope,
        now,
        operation,
        tool_fingerprint,
    }
}

pub(super) async fn seed_running_tool(fixture: &Fixture) -> (AiRunLease, AiToolCallId) {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let message_id = Uuid::new_v4();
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
            title: "Approval test".to_owned(),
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
    .expect("test session should seed");
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id.0,
            session_id: session_id.0,
            input_message_id: message_id,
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
    .expect("test run should seed");
    let lease = fixture
        .run_service
        .claim_next("approval-worker")
        .await
        .expect("claim should succeed")
        .expect("test run should be claimable");
    let lease = fixture
        .run_service
        .start(&lease)
        .await
        .expect("run should start");
    let budget_reservation = AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            principal_kind: "user".to_owned(),
            principal_subject: fixture.principal.subject().to_owned(),
            session_id: lease.session_id().0,
            run_id: lease.run_id().0,
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: "local_harness".to_owned(),
            provider_model: "approval-test".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "approval-pricing-v1".to_owned(),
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
            idempotency_key: format!("approval-provider-turn-{}", lease.run_id().0),
            state: "committed".to_owned(),
            expires_at: (fixture.clock.now() + Duration::hours(1)).unix_timestamp(),
            reconciled_at: Some(fixture.clock.now().unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("committed approval-test budget should insert");
    let checkpoint_id = Uuid::new_v4();
    let protected_state = serde_json::json!({
        "protection": "database_managed",
        "value": {"providerTurn": 1}
    });
    let checkpoint_hash = coordinator_checkpoint_hash(
        lease.run_id(),
        lease.attempt_id(),
        lease.lease_generation(),
        checkpoint_id,
        "provider_turn_persisted",
        "local_harness",
        "approval-test",
        Some("approval-response-1"),
        budget_reservation.id,
        &protected_state,
    )
    .expect("approval provider checkpoint should hash");
    let lease = fixture
        .run_service
        .append_coordinator_checkpoint(
            &lease,
            PreparedCoordinatorCheckpoint {
                native_binding: None,
                id: checkpoint_id,
                checkpoint_kind: "provider_turn_persisted".to_owned(),
                provider_kind: "local_harness".to_owned(),
                provider_model: "approval-test".to_owned(),
                provider_response_id: Some("approval-response-1".to_owned()),
                retained_response_profile: None,
                budget_reservation_id: budget_reservation.id,
                protected_state,
                checkpoint_hash,
                completed_tools: Vec::new(),
            },
        )
        .await
        .expect("approval provider checkpoint should commit");
    let tool_call_id = AiToolCallId::new();
    fixture
        .run_service
        .begin_tool_call(
            &lease,
            PreparedToolCallStart {
                awaits_approval: true,
                execution_provenance: None,
                native_preflight_refusal: None,
                id: tool_call_id.0,
                provider_call_key: format!("approval-provider-call-{}", tool_call_id.0),
                provider_call_id: format!("provider-call-{}", tool_call_id.0),
                provider_kind: "local_harness".to_owned(),
                provider_model: "approval-test".to_owned(),
                provider_response_id: Some("approval-response-1".to_owned()),
                budget_reservation_id: budget_reservation.id,
                provider_turn_index: 0,
                tool_call_index: 0,
                tool_id: "application.change".to_owned(),
                tool_fingerprint: fixture.tool_fingerprint.clone(),
                provider_tool_id: None,
                provider_tool_fingerprint: None,
                protected_arguments: serde_json::json!({"protection": "database_managed", "value": {"id": "resource-1"}}),
                argument_hash: "argument-hash-v1".to_owned(),
                risk: "high_impact".to_owned(),
                idempotency_key: Some(tool_call_id.0.to_string()),
                correlation_id: "approval-correlation".to_owned(),
                causation_id: "approval-causation".to_owned(),
                delegation_reference: None,
                started_event: None,
                expected_owner_principal_kind: "user".to_owned(),
                expected_owner_subject: fixture.principal.subject().to_owned(),
                expected_scope_kind: fixture.scope.kind.clone(),
                expected_scope_id: fixture.scope.id.clone(),
                expected_tenant_id: fixture.scope.tenant_id.clone(),
            },
        )
        .await
        .expect("consequential tool call should stage");
    (lease, tool_call_id)
}

pub(super) fn approval_binding(
    fixture: &Fixture,
    lease: &AiRunLease,
    tool_call_id: AiToolCallId,
) -> (AiApprovalBinding, AiCanonicalActionPreview) {
    let resource = AiApprovalResourceBinding {
        resource_type: "record".to_owned(),
        resource_id: "resource-1".to_owned(),
        expected_version: "version-7".to_owned(),
    };
    let preview = AiCanonicalActionPreview {
        action_kind: "application.change".to_owned(),
        title: "Apply one reviewed change".to_owned(),
        targets: vec![resource.clone()],
        details: serde_json::json!({"changedFields": ["title"]}),
    };
    let binding = AiApprovalBinding {
        tool_call_id,
        session_id: lease.session_id(),
        scope: fixture.scope.clone(),
        tool_fingerprint: fixture.tool_fingerprint.clone(),
        argument_hash: "argument-hash-v1".to_owned(),
        operation: fixture.operation.clone(),
        principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(
            lease.principal_reference(),
        ),
        delegated_actor_subject: None,
        delegation_reference: None,
        policy_version: "policy-v1".to_owned(),
        authorization_state_digest: "auth-state-v1".to_owned(),
        resources: vec![resource],
        preview_hash: preview.stable_hash(),
        broker_origin: None,
    };
    (binding, preview)
}

pub(super) async fn request_wait(
    fixture: &Fixture,
    expires_at: OffsetDateTime,
) -> (AiRequestedApproval, AiToolCallId) {
    let (lease, tool_call_id) = seed_running_tool(fixture).await;
    let (binding, preview) = approval_binding(fixture, &lease, tool_call_id);
    let requested = fixture
        .approval_service
        .request_approval(&lease, binding, preview, expires_at, false)
        .await
        .expect("approval request should park the run");
    (requested, tool_call_id)
}

pub(super) async fn approved_wait(
    fixture: &Fixture,
) -> (
    AiRunLease,
    AiRequestedApproval,
    AiApprovalBinding,
    AiCanonicalActionPreview,
) {
    let (running, tool_call_id) = seed_running_tool(fixture).await;
    let (binding, preview) = approval_binding(fixture, &running, tool_call_id);
    let requested = fixture
        .approval_service
        .request_approval(
            &running,
            binding.clone(),
            preview.clone(),
            fixture.now + Duration::minutes(30),
            true,
        )
        .await
        .expect("approval request should park the run");
    let view = fixture
        .approval_service
        .approval(&fixture.principal, requested.approval_id())
        .await
        .expect("approval read should succeed")
        .expect("approval should be visible");
    fixture
        .approval_service
        .decide_approval(
            &fixture.principal,
            DecideAiApprovalInput {
                id: view.id,
                decision: AiApprovalDecision::Approve,
                expected_version: view.row_version,
            },
        )
        .await
        .expect("approval should be granted");
    (running, requested, binding, preview)
}

pub(super) async fn run(fixture: &Fixture, requested: &AiRequestedApproval) -> AiRunRecord {
    AiRunRecord::find_by_id(&fixture.database, &requested.lease().run_id().0)
        .await
        .unwrap()
        .unwrap()
}

pub(super) async fn approval(
    fixture: &Fixture,
    requested: &AiRequestedApproval,
) -> AiApprovalRecord {
    AiApprovalRecord::find_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .unwrap()
        .unwrap()
}

/// Returns the fixture principal with a different tenant claim.
pub(super) fn other_tenant_principal(principal: &AuthPrincipal) -> AuthPrincipal {
    let AuthPrincipal::User(mut user) = principal.clone() else {
        unreachable!("approval fixture principal is a user session")
    };
    user.token_claims.tenant_id = Some("tenant-other".to_owned());
    AuthPrincipal::User(user)
}
