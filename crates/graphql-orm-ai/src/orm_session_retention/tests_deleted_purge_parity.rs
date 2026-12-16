//! Backend-parity regression tests for deleted-session purging across
//! interrupted tool calls (#1529), unreadable principal references (#1531),
//! and owner mismatches (#1532).

use std::sync::Arc;
#[cfg(not(feature = "_mssql"))]
use std::sync::Mutex;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, Clock as _,
    CurrentPrincipalResolver, FixedClock, MfaAcceptance, PrincipalReference, RecentMfaPolicy,
    ResolvedPrincipal, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
#[cfg(not(feature = "_mssql"))]
use graphql_orm::graphql::filters::StringFilter;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::OrmSchemaModule as _;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::hidden_rows_test_policy::HiddenRows;
use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedToolCallStart, coordinator_checkpoint_hash,
};
use crate::persistence::*;
use crate::{
    AiAccessDecision, AiAccessPolicy, AiApprovalAccessPolicy, AiApprovalAction, AiApprovalBinding,
    AiApprovalDecision, AiApprovalResourceBinding, AiApprovalService as _,
    AiCanonicalActionPreview, AiContentProtectionMode, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape,
    AiError, AiOrmBackend, AiRequestedApproval, AiRunCancellationLimits, AiRunId, AiRunLease,
    AiRunServiceLimits, AiScope, AiSessionAction, AiSessionId, AiToolCallId, AiToolCatalog,
    AiToolDescriptor, AiToolOperationKind, AiToolRisk, DecideAiApprovalInput,
    GraphqlExecutionTargetId, GraphqlOperationContract, OrmAiApprovalService,
    OrmAiRunCancellationService, OrmAiRunService, ToolMaturity,
};
#[cfg(not(feature = "_mssql"))]
use crate::{
    AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiSessionRetentionLimits, AiSessionRetentionService as _,
    AiSessionService as _, OrmAiApprovalWaitReconciliationService, OrmAiSessionRetentionService,
    OrmAiSessionService,
};

#[cfg(not(feature = "_mssql"))]
mod active_leftovers;
#[cfg(not(feature = "_mssql"))]
mod active_message_filtering;
#[cfg(not(feature = "_mssql"))]
mod earlier_attempts;
#[cfg(not(feature = "_mssql"))]
mod leftovers;
#[cfg(not(feature = "_mssql"))]
mod paging_limits;
#[cfg(not(feature = "_mssql"))]
mod row_policy_and_rls;
#[cfg(not(feature = "_mssql"))]
mod row_policy_phases_and_repair;
#[cfg(feature = "_mssql")]
mod sql_server;

const STATIC_TOOL_SDL: &str = r#"
type Query { status: String }
type Mutation { applyReviewedChange(id: ID!): Record! }
type Record { id: ID! }
"#;

#[derive(Clone)]
struct Resolver {
    principal: AuthPrincipal,
    clock: Arc<FixedClock>,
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

pub(super) struct AllowAccess;

#[async_trait]
impl AiAccessPolicy for AllowAccess {
    async fn can_access_scope(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("allow-scope", "policy-v1")
    }

    async fn can_access_session(
        &self,
        _: &AuthPrincipal,
        _: AiSessionId,
        _: AiSessionAction,
    ) -> AiAccessDecision {
        AiAccessDecision::allow("allow-session", "policy-v1")
    }
}

struct AllowApprovals;

#[async_trait]
impl AiApprovalAccessPolicy for AllowApprovals {
    async fn can_access_approval(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionId,
        _: AiApprovalAction,
    ) -> bool {
        true
    }
}

pub(super) struct Protection(pub(super) AiScope);

#[async_trait]
impl AiContentProtectionPolicyResolver for Protection {
    async fn resolve(
        &self,
        _: &AuthPrincipal,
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

#[cfg(not(feature = "_mssql"))]
struct ContinueWaiting;

#[cfg(not(feature = "_mssql"))]
#[async_trait]
impl AiApprovalWaitReconciliationPolicy for ContinueWaiting {
    async fn evaluate_wait(
        &self,
        _: &AuthPrincipal,
        _: &AiApprovalWaitPolicyContext,
    ) -> Result<AiApprovalWaitPolicyDecision, AiError> {
        AiApprovalWaitPolicyDecision::continue_waiting("wait-policy-v1")
    }
}

pub(super) struct PurgeFixture {
    pub(super) database: Database<AiOrmBackend>,
    pub(super) run_service: OrmAiRunService,
    pub(super) approval_service: OrmAiApprovalService,
    pub(super) clock: Arc<FixedClock>,
    pub(super) principal: AuthPrincipal,
    pub(super) scope: AiScope,
    pub(super) operation: GraphqlOperationContract,
    pub(super) tool_fingerprint: String,
    #[cfg(not(feature = "sqlite"))]
    pub(super) _server: crate::durable_database::OwnedServer,
}

impl PurgeFixture {
    pub(super) async fn new() -> Self {
        #[cfg(feature = "sqlite")]
        let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        #[cfg(not(feature = "sqlite"))]
        let (server, database) = crate::durable_database::owned_database()
            .await
            .expect("owned database is required for retention parity");
        let module = crate::AiSchemaModule;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-purge-parity-v1",
                "AI deleted session purge parity",
                module.entities(),
            )
            .await
            .expect("AI schema should plan");
        #[cfg(feature = "sqlite")]
        database
            .schema()
            .apply_migration(&plan, ApplyOptions::default())
            .await
            .expect("AI schema should apply");
        #[cfg(not(feature = "sqlite"))]
        crate::durable_database::apply_parity_migration(&server, &database, &plan).await;
        crate::orm_runtime_recovery::open_test_epoch(&database).await;

        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let assurance = SessionAssurance::new(
            now,
            ["otp", "pwd"],
            Some("urn:test:loa:2".to_owned()),
            Some("test".to_owned()),
            MfaAcceptance::Satisfied,
        )
        .unwrap();
        let principal = AuthPrincipal::from(
            AuthUser::new("purge-owner".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                    tenant_id: Some("tenant-purge".to_owned()),
                    auth_time: Some(now.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:test:loa:2".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        let scope = AiScope::new("tenant", "tenant-purge").with_tenant_id("tenant-purge");
        let clock = Arc::new(FixedClock::new(now));
        let run_limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
            .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
            .unwrap();
        let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
        let disclosure = AiDisclosureSchema::new(
            "purge-result-v1",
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
        .unwrap();
        let document =
            "mutation ApplyReviewedChange($id: ID!) { applyReviewedChange(id: $id) { id } }";
        let operation = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("application-primary").unwrap(),
            crate::finished_schema_fingerprint(STATIC_TOOL_SDL),
            "ApplyReviewedChange",
            document,
            "projection-v1",
            disclosure.fingerprint().to_owned(),
        )
        .unwrap();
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
        .unwrap()
        .with_result_projection("projection-v1")
        .with_graphql_contract(operation.clone())
        .with_maturity(ToolMaturity::SupervisedWrite)
        .with_risk(AiToolRisk::HighImpact, crate::AiApprovalRule::OneShot);
        let tool_fingerprint = descriptor.fingerprint.clone();
        let mut catalog = AiToolCatalog::new();
        catalog
            .register_with_disclosure(STATIC_TOOL_SDL, descriptor, disclosure)
            .unwrap();
        let resolver = Arc::new(Resolver {
            principal: principal.clone(),
            clock: clock.clone(),
        });
        let approval_service = OrmAiApprovalService::new(
            database.clone(),
            run_service.clone(),
            resolver,
            Arc::new(AllowApprovals),
            Arc::new(catalog),
            RecentMfaPolicy {
                maximum_age: Duration::days(30),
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
        Self {
            database,
            run_service,
            approval_service,
            clock,
            principal,
            scope,
            operation,
            tool_fingerprint,
            #[cfg(not(feature = "sqlite"))]
            _server: server,
        }
    }

    #[cfg(not(feature = "_mssql"))]
    pub(super) fn reconciler(&self, scan_window: usize) -> OrmAiApprovalWaitReconciliationService {
        OrmAiApprovalWaitReconciliationService::new(
            self.database.clone(),
            self.run_service.clone(),
            Arc::new(Resolver {
                principal: self.principal.clone(),
                clock: self.clock.clone(),
            }),
            Arc::new(ContinueWaiting),
            Arc::new(Protection(self.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            self.clock.clone(),
        )
        .with_limits(
            AiApprovalWaitReconciliationLimits::new(
                Duration::minutes(5),
                Duration::days(3_650),
                scan_window,
            )
            .unwrap(),
        )
    }

    pub(super) fn cancellation_service(
        &self,
        database: Database<AiOrmBackend>,
    ) -> OrmAiRunCancellationService {
        OrmAiRunCancellationService::new(
            database,
            Arc::new(AllowAccess),
            Arc::new(Protection(self.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(Resolver {
                principal: self.principal.clone(),
                clock: self.clock.clone(),
            }),
            self.clock.clone(),
            AiRunCancellationLimits::default(),
            Arc::new(crate::AiRunCancellationHub::new(8).unwrap()),
        )
    }

    pub(super) fn disposition_service(
        &self,
        database: Database<AiOrmBackend>,
    ) -> crate::OrmAiRunDispositionService {
        crate::OrmAiRunDispositionService::new(
            database,
            Arc::new(AllowAccess),
            Arc::new(Protection(self.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            Arc::new(Resolver {
                principal: self.principal.clone(),
                clock: self.clock.clone(),
            }),
            self.clock.clone(),
            crate::AiRunDispositionLimits::default(),
        )
    }

    pub(super) async fn ensure_user_message(&self, session_id: Uuid, run_id: Uuid) -> Uuid {
        let run = AiRunRecord::find_by_id(&self.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        if AiMessageRecord::find_by_id(&self.database, &run.input_message_id)
            .await
            .unwrap()
            .is_none()
        {
            AiMessageRecord::insert(
                &self.database,
                CreateAiMessageRecordInput {
                    id: run.input_message_id,
                    session_id,
                    sequence: 1,
                    message_role: "user".to_owned(),
                    author_principal_kind: Some("user".to_owned()),
                    author_subject: Some(self.principal.subject().to_owned()),
                    client_message_id: Some(Uuid::new_v4()),
                    content_hash: Some("1".repeat(64)),
                    run_id: Some(run_id),
                    provider_kind: None,
                    provider_model: None,
                    protected_preview: None,
                    block_count: 1,
                    completion_state: "complete".to_owned(),
                    finalized_at: Some(self.clock.now().unix_timestamp()),
                    content_purged_at: None,
                },
            )
            .await
            .unwrap();
        }
        run.input_message_id
    }

    pub(super) async fn stage_prepared_native_approval(&self) -> (AiRunLease, AiToolCallId, Uuid) {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let message_id = Uuid::new_v4();
        AiSessionRecord::insert(
            &self.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id.0,
                owner_principal_kind: "user".to_owned(),
                owner_subject: self.principal.subject().to_owned(),
                tenant_id: self.scope.tenant_id.clone(),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                title: "Purge native approval title".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: self.clock.now().unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .unwrap();
        AiRunRecord::insert(
            &self.database,
            CreateAiRunRecordInput {
                effect_free_generation: None,
                assistant_output_generation: None,
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id.0,
                session_id: session_id.0,
                input_message_id: message_id,
                principal_reference: serde_json::to_value(self.principal.reference()).unwrap(),
                state: "queued".to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(self.clock.now().unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .unwrap();
        let lease = self
            .run_service
            .claim_next("purge-native-worker")
            .await
            .unwrap()
            .unwrap();
        let lease = self.run_service.start(&lease).await.unwrap();
        let budget = AiBudgetReservationRecord::insert(
            &self.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: serde_json::json!([]),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                tenant_id: self.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: self.principal.subject().to_owned(),
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: "local_harness".to_owned(),
                provider_model: "purge-test".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "purge-pricing-v1".to_owned(),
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
                idempotency_key: format!("purge-native-turn-{}", lease.run_id().0),
                state: "uncertain".to_owned(),
                expires_at: (self.clock.now() + Duration::hours(1)).unix_timestamp(),
                reconciled_at: None,
                settlement_examined_at: 0,
            },
        )
        .await
        .unwrap();
        let call_id = Uuid::new_v4();
        let prepared = self
            .run_service
            .prepare_native_approval(
                &lease,
                PreparedToolCallStart {
                    awaits_approval: true,
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: call_id,
                    provider_call_key: format!("purge-native-key-{call_id}"),
                    provider_call_id: format!("call-{call_id}"),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "purge-test".to_owned(),
                    provider_response_id: Some(format!("resp-{call_id}")),
                    budget_reservation_id: budget.id,
                    provider_turn_index: 0,
                    tool_call_index: 0,
                    tool_id: "application.change".to_owned(),
                    tool_fingerprint: self.tool_fingerprint.clone(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments: serde_json::json!({"ciphertext": "native-args"}),
                    argument_hash: "argument-hash-v1".to_owned(),
                    risk: "high_impact".to_owned(),
                    idempotency_key: None,
                    correlation_id: "purge-native-correlation".to_owned(),
                    causation_id: "purge-native-causation".to_owned(),
                    delegation_reference: None,
                    started_event: None,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: self.principal.subject().to_owned(),
                    expected_scope_kind: self.scope.kind.clone(),
                    expected_scope_id: self.scope.id.clone(),
                    expected_tenant_id: self.scope.tenant_id.clone(),
                },
                crate::orm_native_approvals::PreparedNativeApprovalCandidate {
                    binding_hash: "a".repeat(64),
                    preview_hash: "c".repeat(64),
                    protected_preparation: serde_json::json!({"ciphertext": "native-prep"}),
                    prepared_event: crate::orm_runs::PreparedToolLifecycleEvent {
                        event_id: Uuid::new_v4(),
                        inbox_event_id: Uuid::new_v4(),
                        protected_event: serde_json::json!({"ciphertext": "prep-event"}),
                        protected_inbox_event: serde_json::json!({"ciphertext": "prep-inbox"}),
                    },
                },
            )
            .await
            .unwrap();
        (prepared.lease().clone(), AiToolCallId(call_id), budget.id)
    }

    pub(super) fn approval_binding(
        &self,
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
            scope: self.scope.clone(),
            tool_fingerprint: self.tool_fingerprint.clone(),
            argument_hash: "argument-hash-v1".to_owned(),
            operation: self.operation.clone(),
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

    /// A run whose tool call was started and may have taken effect.
    pub(super) async fn stage_executing_tool(
        &self,
        risk: &str,
    ) -> (AiRunLease, AiToolCallId, Uuid) {
        let (lease, budget_id) = self.stage_started_run().await;
        let (lease, tool_call_id) = self.begin_tool(&lease, budget_id, risk, false).await;
        (lease, tool_call_id, budget_id)
    }

    /// A running run with one settled provider turn and no tool call.
    pub(super) async fn stage_started_run(&self) -> (AiRunLease, Uuid) {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let message_id = Uuid::new_v4();
        AiSessionRecord::insert(
            &self.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id.0,
                owner_principal_kind: "user".to_owned(),
                owner_subject: self.principal.subject().to_owned(),
                tenant_id: self.scope.tenant_id.clone(),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                title: "Purge parity secret title".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: self.clock.now().unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .unwrap();
        AiRunRecord::insert(
            &self.database,
            CreateAiRunRecordInput {
                effect_free_generation: None,
                assistant_output_generation: None,
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id.0,
                session_id: session_id.0,
                input_message_id: message_id,
                principal_reference: serde_json::to_value(self.principal.reference()).unwrap(),
                state: "queued".to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(self.clock.now().unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .unwrap();
        let lease = self
            .run_service
            .claim_next("purge-worker")
            .await
            .unwrap()
            .unwrap();
        let lease = self.run_service.start(&lease).await.unwrap();
        let budget = AiBudgetReservationRecord::insert(
            &self.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: serde_json::json!([]),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                tenant_id: self.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: self.principal.subject().to_owned(),
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: "local_harness".to_owned(),
                provider_model: "purge-test".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "purge-pricing-v1".to_owned(),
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
                idempotency_key: format!("purge-turn-{}", lease.run_id().0),
                state: "committed".to_owned(),
                expires_at: (self.clock.now() + Duration::hours(1)).unix_timestamp(),
                reconciled_at: Some(self.clock.now().unix_timestamp()),
                settlement_examined_at: 0,
            },
        )
        .await
        .unwrap();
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
            "purge-test",
            Some("purge-response-1"),
            budget.id,
            &protected_state,
        )
        .unwrap();
        let lease = self
            .run_service
            .append_coordinator_checkpoint(
                &lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id: checkpoint_id,
                    checkpoint_kind: "provider_turn_persisted".to_owned(),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "purge-test".to_owned(),
                    provider_response_id: Some("purge-response-1".to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: budget.id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: Vec::new(),
                },
            )
            .await
            .unwrap();
        (lease, budget.id)
    }

    pub(super) async fn begin_tool(
        &self,
        lease: &AiRunLease,
        budget_id: Uuid,
        risk: &str,
        awaits_approval: bool,
    ) -> (AiRunLease, AiToolCallId) {
        self.try_begin_tool(lease, budget_id, risk, awaits_approval)
            .await
            .unwrap()
    }

    /// Starts one tool call under `lease`, or reports why it cannot start.
    pub(super) async fn try_begin_tool(
        &self,
        lease: &AiRunLease,
        budget_id: Uuid,
        risk: &str,
        awaits_approval: bool,
    ) -> Result<(AiRunLease, AiToolCallId), crate::AiError> {
        let tool_call_id = AiToolCallId::new();
        let lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    awaits_approval,
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: tool_call_id.0,
                    provider_call_key: format!("purge-call-key-{}", tool_call_id.0),
                    provider_call_id: format!("purge-call-{}", tool_call_id.0),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "purge-test".to_owned(),
                    provider_response_id: Some("purge-response-1".to_owned()),
                    budget_reservation_id: budget_id,
                    provider_turn_index: 0,
                    tool_call_index: 0,
                    tool_id: "application.change".to_owned(),
                    tool_fingerprint: self.tool_fingerprint.clone(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments: serde_json::json!({
                        "protection": "database_managed",
                        "value": {"id": "record-1"}
                    }),
                    argument_hash: "argument-hash-v1".to_owned(),
                    risk: risk.to_owned(),
                    idempotency_key: Some(tool_call_id.0.to_string()),
                    correlation_id: "purge-correlation".to_owned(),
                    causation_id: "purge-causation".to_owned(),
                    delegation_reference: None,
                    started_event: None,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: self.principal.subject().to_owned(),
                    expected_scope_kind: self.scope.kind.clone(),
                    expected_scope_id: self.scope.id.clone(),
                    expected_tenant_id: self.scope.tenant_id.clone(),
                },
            )
            .await?;
        Ok((lease, tool_call_id))
    }

    pub(super) async fn stage_approval_wait(&self) -> (AiRequestedApproval, AiToolCallId, Uuid) {
        let (lease, budget_id) = self.stage_started_run().await;
        let (lease, tool_call_id) = self
            .begin_tool(&lease, budget_id, "high_impact", true)
            .await;
        let (binding, preview) = self.approval_binding(&lease, tool_call_id);
        let requested = self
            .approval_service
            .request_approval(
                &lease,
                binding,
                preview,
                self.clock.now() + Duration::hours(2),
                false,
            )
            .await
            .unwrap();
        (requested, tool_call_id, budget_id)
    }

    #[cfg(not(feature = "_mssql"))]
    pub(super) async fn ensure_retention_policy(&self) {
        let scope_key = crate::ai_scope_key(&self.scope);
        if AiRetentionPolicyRecord::query(self.database.pool())
            .filter(AiRetentionPolicyRecordWhereInput {
                scope_key: Some(StringFilter {
                    eq: Some(scope_key.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(1)
            .fetch_all()
            .await
            .unwrap()
            .is_empty()
        {
            AiRetentionPolicyRecord::insert(
                &self.database,
                CreateAiRetentionPolicyRecordInput {
                    scope_key: Some(scope_key),
                    scope_kind: self.scope.kind.clone(),
                    scope_id: self.scope.id.clone(),
                    tenant_id: self.scope.tenant_id.clone(),
                    delta_retention_seconds: 60,
                    message_retention_seconds: None,
                    raw_payload_retention_seconds: 86_400,
                    audit_retention_seconds: 60,
                    deleted_content_purge_seconds: 60,
                    provider_file_delete_required: true,
                    inbox_event_retention_seconds: Some(60),
                    inbox_minimum_events: Some(1),
                },
            )
            .await
            .unwrap();
        }
    }

    #[cfg(not(feature = "_mssql"))]
    pub(super) async fn delete_session(&self, session_id: Uuid) {
        let sessions = OrmAiSessionService::new(
            self.database.clone(),
            Arc::new(AllowAccess),
            Arc::new(Protection(self.scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
        )
        .with_clock(self.clock.clone());
        assert!(
            sessions
                .delete_session(&self.principal, AiSessionId(session_id))
                .await
                .unwrap()
        );
    }

    #[cfg(not(feature = "_mssql"))]
    pub(super) async fn purge_to_deleted(&self, session_id: Uuid) -> bool {
        self.ensure_retention_policy().await;
        let retention = OrmAiSessionRetentionService::new(
            self.database.clone(),
            Arc::new(FixedClock::new(self.clock.now() + Duration::minutes(5))),
            AiSessionRetentionLimits::default(),
        );
        for _ in 0..8 {
            let mut cursor = None;
            loop {
                let report = retention.prune_session_content(cursor).await.unwrap();
                assert_eq!(report.sessions_failed, 0, "{report:?}");
                cursor = report.next_session_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            let session = AiSessionRecord::find_by_id(&self.database, &session_id)
                .await
                .unwrap()
                .unwrap();
            if session.state == "deleted" && session.title.is_empty() {
                return true;
            }
        }
        false
    }
}

/// #1529: Worker crash after a tool call starts closes the run as
/// `recovery_required` and closes the call/step as `recovery_required`
/// (unknown outcome), allowing deleted sessions to purge whether deleted
/// before or after lease recovery.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_purges_after_worker_crash_during_tool_call() {
    let fixture = PurgeFixture::new().await;
    for (case, delete_before, consumed_approval) in [
        ("unapproved_delete_before", true, false),
        ("unapproved_delete_after", false, false),
        ("consumed_approval_delete_before", true, true),
        ("consumed_approval_delete_after", false, true),
    ] {
        let (session_id, run_id, tool_call_id, approval_id) = if consumed_approval {
            let (requested, tool_call_id, _) = fixture.stage_approval_wait().await;
            let view = fixture
                .approval_service
                .approval(&fixture.principal, requested.approval_id())
                .await
                .unwrap()
                .unwrap();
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
                .unwrap();
            let (binding, preview) = fixture.approval_binding(requested.lease(), tool_call_id);
            let consumed = fixture
                .approval_service
                .consume_approval(
                    requested.lease(),
                    requested.approval_id(),
                    &binding,
                    &preview,
                )
                .await
                .unwrap();
            (
                consumed.lease().session_id().0,
                consumed.lease().run_id().0,
                tool_call_id,
                Some(requested.approval_id().0),
            )
        } else {
            let (lease, tool_call_id, _) = fixture.stage_executing_tool("read_only").await;
            (lease.session_id().0, lease.run_id().0, tool_call_id, None)
        };

        if delete_before {
            fixture.delete_session(session_id).await;
        }
        // Expire the lease without completing the tool call (worker crash).
        fixture.clock.advance(Duration::hours(2));
        let recovery = fixture.run_service.recover_expired_leases().await.unwrap();
        assert_eq!(recovery.recovery_required, 1, "{case}: {recovery:?}");

        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required", "{case}");
        assert_eq!(
            run.error_code.as_deref(),
            Some("lease_expired_after_start"),
            "{case}"
        );
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "recovery_required", "{case}");
        assert_eq!(
            call.authorization_code.as_deref(),
            Some("lease_expired_after_start"),
            "{case}"
        );
        assert!(call.completed_at.is_some(), "{case}");
        assert!(call.protected_result.is_none(), "{case}");
        let step = AiRunStepRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(step.state, "recovery_required", "{case}");
        assert!(step.finished_at.is_some(), "{case}");
        if let Some(approval_id) = approval_id {
            let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(approval.state, "consumed", "{case}");
            assert_eq!(approval.consumed_uses, 1, "{case}");
        }

        if !delete_before {
            fixture.delete_session(session_id).await;
        }
        assert!(
            fixture.purge_to_deleted(session_id).await,
            "{case}: deleted session should purge after crash recovery"
        );
        let purged_call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert!(purged_call.protected_arguments.is_none(), "{case}");
        assert!(purged_call.payload_purged_at.is_some(), "{case}");
    }
}

/// #1529: An approval wait closed as `approval_wait_linkage_invalid` closes
/// its tool call and step as `recovery_required` so deleted sessions purge
/// whether deleted before or after reconciliation.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_purges_after_approval_wait_linkage_invalid() {
    let fixture = PurgeFixture::new().await;
    for (defect, delete_before) in [
        ("argument_hash_mismatch", true),
        ("argument_hash_mismatch", false),
        ("missing_reservation", true),
        ("missing_step", false),
        ("missing_approval", true),
    ] {
        let (requested, tool_call_id, budget_id) = fixture.stage_approval_wait().await;
        let session_id = requested.lease().session_id().0;
        let run_id = requested.lease().run_id().0;
        let approval_id = requested.approval_id().0;
        match defect {
            "argument_hash_mismatch" => {
                AiApprovalRecord::update_by_id(
                    &fixture.database,
                    &approval_id,
                    UpdateAiApprovalRecordInput {
                        argument_hash: Some("tampered-hash".to_owned()),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }
            "missing_reservation" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_budget_reservations WHERE id = '{budget_id}'"
                    ),
                )
                .await;
            }
            "missing_step" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
                        tool_call_id.0
                    ),
                )
                .await;
            }
            "missing_approval" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!("DELETE FROM graphql_orm_ai_approvals WHERE id = '{approval_id}'"),
                )
                .await;
            }
            _ => unreachable!(),
        }

        if delete_before {
            fixture.delete_session(session_id).await;
        }
        let report = fixture
            .reconciler(16)
            .reconcile_waits("linkage-worker")
            .await
            .unwrap();
        assert_eq!(
            report.recovery_required, 1,
            "{defect}/{delete_before}: {report:?}"
        );
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required", "{defect}");
        assert_eq!(
            run.error_code.as_deref(),
            Some("approval_wait_linkage_invalid"),
            "{defect}"
        );
        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "recovery_required", "{defect}");
        assert!(call.completed_at.is_some(), "{defect}");

        if !delete_before {
            fixture.delete_session(session_id).await;
        }
        assert!(
            fixture.purge_to_deleted(session_id).await,
            "{defect}/{delete_before}: deleted session should purge"
        );
    }
}

/// #1529 bounded scan + row policy: when a row policy hides `AiRunStepRecord`
/// on more expired runs than the lease-recovery window holds, those runs are
/// skipped (never closing the call without its step) and a healthy expired run
/// behind them is still recovered.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_lease_recovery_hidden_step_skips_and_does_not_starve_window() {
    let fixture = PurgeFixture::new().await;
    let hidden = HiddenRows::default();
    let mut staged = Vec::new();
    for _ in 0..4 {
        let (lease, call_id, _) = fixture.stage_executing_tool("read_only").await;
        staged.push((lease.run_id().0, call_id.0));
    }
    // Put the healthy run behind the 3 hidden runs via `recovery_examined_at`
    // so the 3 hidden runs always fill the first window of 2 ahead of the
    // healthy run on every backend (including SQL Server UUID ordering).
    let (healthy_run_id, healthy_call) = staged.pop().unwrap();
    AiRunRecord::update_by_id(
        &fixture.database,
        &healthy_run_id,
        UpdateAiRunRecordInput {
            recovery_examined_at: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let hidden_runs = staged;
    for (_, call_id) in &hidden_runs {
        hidden.hide("AiRunStepRecord", *call_id);
    }

    fixture.clock.advance(Duration::hours(2));
    let guarded_limits = AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 2, 2, 8)
        .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
        .unwrap();
    let guarded_runs = OrmAiRunService::new(
        hidden.guard(&fixture.database),
        fixture.clock.clone(),
        guarded_limits,
    );

    let first = guarded_runs.recover_expired_leases().await.unwrap();
    assert_eq!(first.skipped, 2, "{first:?}");
    assert_eq!(first.recovery_required, 0, "{first:?}");

    fixture.clock.advance(Duration::seconds(1));
    let second = guarded_runs.recover_expired_leases().await.unwrap();
    assert_eq!(second.skipped, 1, "{second:?}");
    assert_eq!(second.recovery_required, 1, "{second:?}");

    let healthy_run = AiRunRecord::find_by_id(&fixture.database, &healthy_run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(healthy_run.state, "recovery_required");
    let healthy_call_row = AiToolCallRecord::find_by_id(&fixture.database, &healthy_call)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(healthy_call_row.state, "recovery_required");
    for (run_id, call_id) in hidden_runs {
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "running");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "executing");
    }
}

/// #1531: An approval wait with an unreadable `principal_reference` closes and
/// purges when its session is deleting, stays open for active and archived
/// sessions even after expiry, and more active unreadable waits than the scan
/// window do not block a deleting wait behind them.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_unreadable_principal_reference_wait_closes_and_purges_only_when_deleting()
{
    let fixture = PurgeFixture::new().await;
    // Stage 3 active/archived waits (more than window=2) plus 1 deleting wait.
    let mut kept = Vec::new();
    for archived in [false, true, false] {
        let (requested, _, _) = fixture.stage_approval_wait().await;
        let session_id = requested.lease().session_id().0;
        let run_id = requested.lease().run_id().0;
        if archived {
            AiSessionRecord::update_by_id(
                &fixture.database,
                &session_id,
                UpdateAiSessionRecordInput {
                    state: Some("archived".to_owned()),
                    archived_at: Some(Some(fixture.clock.now().unix_timestamp())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        AiRunRecord::update_by_id(
            &fixture.database,
            &run_id,
            UpdateAiRunRecordInput {
                principal_reference: Some(serde_json::json!({"damaged": true})),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        kept.push((run_id, requested.approval_id().0, archived));
    }

    let (deleting_wait, deleting_call, _) = fixture.stage_approval_wait().await;
    let deleting_session_id = deleting_wait.lease().session_id().0;
    let deleting_run_id = deleting_wait.lease().run_id().0;
    let deleting_approval_id = deleting_wait.approval_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &deleting_run_id,
        UpdateAiRunRecordInput {
            principal_reference: Some(serde_json::json!({"damaged": true})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture.delete_session(deleting_session_id).await;

    // Move well past approval expiry: active/archived must STILL stay open.
    fixture.clock.advance(Duration::days(10));
    let reconciler = fixture.reconciler(2);
    let mut total_expired = 0;
    let mut total_skipped = 0;
    for _ in 0..3 {
        let report = reconciler
            .reconcile_waits("unreadable-ref-worker")
            .await
            .unwrap();
        total_expired += report.cancelled_expired;
        total_skipped += report.skipped;
    }
    assert_eq!(total_expired, 1, "deleting wait should close across pages");
    assert!(
        total_skipped >= 3,
        "active/archived waits should be skipped"
    );

    let closed_run = AiRunRecord::find_by_id(&fixture.database, &deleting_run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed_run.state, "cancelled");
    assert_eq!(
        closed_run.error_code.as_deref(),
        Some("approval_wait_session_unavailable")
    );
    let closed_approval = AiApprovalRecord::find_by_id(&fixture.database, &deleting_approval_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed_approval.state, "expired");
    assert_eq!(closed_approval.consumed_uses, 0);
    let closed_call = AiToolCallRecord::find_by_id(&fixture.database, &deleting_call.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed_call.state, "approval_expired");

    assert!(
        fixture.purge_to_deleted(deleting_session_id).await,
        "deleting session with unreadable principal reference should purge"
    );

    for (run_id, approval_id, archived) in kept {
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "waiting_approval", "archived={archived}");
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approval.state, "pending", "archived={archived}");
    }
}

#[cfg(not(feature = "_mssql"))]
tokio::task_local! {
    static TASK_WARNING_BUFFER: Arc<Mutex<Vec<String>>>;
}

/// Process-global test subscriber shared by retention warning capture and the
/// SQLite set-delete SQL recorder so no callsite can be cached as
/// `Interest::never()` by another test thread and only one subscriber calls
/// `set_global_default` in the `graphql-orm-ai` unit-test binary.
#[cfg(not(feature = "_mssql"))]
#[derive(Clone, Default)]
struct RetentionTestSubscriber {
    #[cfg(feature = "sqlite")]
    delete_sql: Arc<Mutex<Vec<String>>>,
    #[cfg(feature = "sqlite")]
    delete_sql_readers: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(not(feature = "_mssql"))]
impl tracing::Subscriber for RetentionTestSubscriber {
    fn register_callsite(
        &self,
        metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if *metadata.level() <= tracing::Level::WARN {
            return tracing::subscriber::Interest::sometimes();
        }
        #[cfg(feature = "sqlite")]
        if metadata.target().split_once("::") == Some(("sqlx", "query")) {
            return tracing::subscriber::Interest::sometimes();
        }
        tracing::subscriber::Interest::never()
    }

    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        if *metadata.level() <= tracing::Level::WARN && TASK_WARNING_BUFFER.try_with(|_| ()).is_ok()
        {
            return true;
        }
        #[cfg(feature = "sqlite")]
        if metadata.target().split_once("::") == Some(("sqlx", "query"))
            && self
                .delete_sql_readers
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        {
            return true;
        }
        false
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let metadata = event.metadata();
        #[cfg(feature = "sqlite")]
        if metadata.target().split_once("::") == Some(("sqlx", "query"))
            && self
                .delete_sql_readers
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        {
            struct SqlVisitor<'a>(&'a Mutex<Vec<String>>);
            impl tracing::field::Visit for SqlVisitor<'_> {
                fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "db.statement" && value.trim_start().starts_with("DELETE ") {
                        self.0.lock().unwrap().push(value.to_owned());
                    }
                }
            }
            event.record(&mut SqlVisitor(&self.delete_sql));
        }
        if *metadata.level() <= tracing::Level::WARN {
            let _ = TASK_WARNING_BUFFER.try_with(|buffer| {
                struct Visitor(String);
                impl tracing::field::Visit for Visitor {
                    fn record_debug(
                        &mut self,
                        field: &tracing::field::Field,
                        value: &dyn std::fmt::Debug,
                    ) {
                        self.0.push_str(&format!(" {}={value:?}", field.name()));
                    }
                    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                        self.0.push_str(&format!(" {}={value}", field.name()));
                    }
                }
                let mut visitor = Visitor(String::new());
                event.record(&mut visitor);
                buffer.lock().unwrap().push(visitor.0);
            });
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[cfg(not(feature = "_mssql"))]
fn global_retention_test_subscriber() -> &'static RetentionTestSubscriber {
    static SUBSCRIBER: std::sync::OnceLock<RetentionTestSubscriber> = std::sync::OnceLock::new();
    SUBSCRIBER.get_or_init(|| {
        let subscriber = RetentionTestSubscriber::default();
        tracing::subscriber::set_global_default(subscriber.clone())
            .expect("retention test global tracing subscriber must install cleanly");
        subscriber
    })
}

/// Captures the SQLite driver's query-log `DELETE ` statements emitted while the guard is live
/// via the shared global retention test subscriber.
#[cfg(feature = "sqlite")]
pub(super) struct DeleteSqlCaptureGuard {
    subscriber: &'static RetentionTestSubscriber,
    start: usize,
}

#[cfg(feature = "sqlite")]
impl DeleteSqlCaptureGuard {
    pub(super) fn start() -> Self {
        let subscriber = global_retention_test_subscriber();
        subscriber
            .delete_sql_readers
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let start = subscriber.delete_sql.lock().unwrap().len();
        Self { subscriber, start }
    }

    pub(super) fn statements(&self) -> Vec<String> {
        self.subscriber.delete_sql.lock().unwrap()[self.start..].to_vec()
    }
}

#[cfg(feature = "sqlite")]
impl Drop for DeleteSqlCaptureGuard {
    fn drop(&mut self) {
        self.subscriber
            .delete_sql_readers
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Runs `future` while collecting `WARN` and `ERROR` events emitted on the
/// current async task through the process-global `RetentionTestSubscriber`.
/// Because the global subscriber always returns `Interest::sometimes()` for
/// warnings and records only while `TASK_WARNING_BUFFER` is set on the task,
/// another thread reaching a callsite first cannot disable capture for this
/// task and concurrent tests do not leak warnings into one another.
#[cfg(not(feature = "_mssql"))]
pub(super) async fn capture_warnings_during<F, T>(future: F) -> (T, Vec<String>)
where
    F: std::future::Future<Output = T>,
{
    let _ = global_retention_test_subscriber();
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let output = TASK_WARNING_BUFFER.scope(buffer.clone(), future).await;
    let logs = buffer.lock().unwrap().clone();
    (output, logs)
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn capture_warnings_during_captures_callsite_first_hit_on_another_thread() {
    fn emit_first_elsewhere() {
        tracing::warn!(probe = "g2_elsewhere", "g2 callsite first hit elsewhere");
    }
    fn emit_control() {
        tracing::warn!(probe = "g2_control", "g2 callsite control");
    }

    let ((), logs) = capture_warnings_during(async {
        std::thread::spawn(emit_first_elsewhere).join().unwrap();
        emit_first_elsewhere();
    })
    .await;
    assert_eq!(
        logs.iter()
            .filter(|line| line.contains("g2 callsite first hit elsewhere"))
            .count(),
        1,
        "global subscriber must still capture warning after another thread hits the callsite first: {logs:?}"
    );

    let ((), control_logs) = capture_warnings_during(async {
        emit_control();
        std::thread::spawn(emit_control).join().unwrap();
        emit_control();
    })
    .await;
    assert_eq!(
        control_logs
            .iter()
            .filter(|line| line.contains("g2 callsite control"))
            .count(),
        2,
        "task-local buffer must isolate spawned threads from the capturing task: {control_logs:?}"
    );
}

/// #1532: When a session's owner differs from its run's owner, reconciliation
/// skips its wait, retention refuses to purge it (`sessions_failed`), logs the
/// affected session ID without content or principal data, and does not starve
/// healthy deleting sessions behind more mismatched sessions than one page.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_owner_mismatch_refuses_automatically_logs_session_id_and_does_not_starve_page()
 {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let mut mismatched = Vec::new();
    for index in 0..3 {
        let (requested, _, _) = fixture.stage_approval_wait().await;
        let session_id = requested.lease().session_id().0;
        let run_id = requested.lease().run_id().0;
        fixture.delete_session(session_id).await;
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session_id,
            UpdateAiSessionRecordInput {
                owner_subject: Some(format!("different-owner-{index}")),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        mismatched.push((session_id, run_id));
    }

    // One healthy deleting session behind the 3 mismatched sessions.
    let (healthy_wait, _, _) = fixture.stage_approval_wait().await;
    let healthy_session_id = healthy_wait.lease().session_id().0;
    fixture.delete_session(healthy_session_id).await;

    let rec = fixture
        .reconciler(16)
        .reconcile_waits("mismatch-worker")
        .await
        .unwrap();
    assert_eq!(rec.skipped, 3, "{rec:?}");
    assert_eq!(rec.cancelled_expired, 1, "{rec:?}");

    let mut captured_logs = Vec::new();
    let limits = AiSessionRetentionLimits::new(2, 200, 100, 1_000).unwrap();
    let retention = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
        limits,
    );

    let mut total_failed = 0;
    for _ in 0..6 {
        let mut cursor = None;
        loop {
            let (report, page_logs) =
                capture_warnings_during(retention.prune_session_content(cursor)).await;
            let report = report.unwrap();
            captured_logs.extend(page_logs);
            total_failed += report.sessions_failed;
            cursor = report.next_session_cursor;
            if cursor.is_none() {
                break;
            }
        }
        let healthy = AiSessionRecord::find_by_id(&fixture.database, &healthy_session_id)
            .await
            .unwrap()
            .unwrap();
        if healthy.state == "deleted" {
            break;
        }
    }

    assert!(total_failed >= 3, "mismatched sessions must fail retention");
    let healthy = AiSessionRecord::find_by_id(&fixture.database, &healthy_session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        healthy.state, "deleted",
        "healthy session behind mismatched sessions must still purge"
    );

    let logs = captured_logs;
    for (session_id, run_id) in &mismatched {
        let session = AiSessionRecord::find_by_id(&fixture.database, session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            session.state, "deleting",
            "mismatched session must stay unpurged"
        );
        let run = AiRunRecord::find_by_id(&fixture.database, run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            run.state, "waiting_approval",
            "mismatched wait must stay open"
        );
        assert!(
            logs.iter()
                .any(|line| line.contains(&session_id.to_string())),
            "retention warning log must name session {session_id}: {logs:?}"
        );
    }
    for line in &logs {
        assert!(
            !line.contains("Purge parity secret title"),
            "no title content in logs: {line}"
        );
        assert!(
            !line.contains("different-owner"),
            "no principal subject in logs: {line}"
        );
        assert!(
            !line.contains("purge-owner"),
            "no principal subject in logs: {line}"
        );
    }
}

fn extract_sql_blocks_under(markdown: &str, heading: &str) -> Vec<String> {
    let start = markdown
        .find(heading)
        .unwrap_or_else(|| panic!("missing heading {heading:?}"));
    let after = &markdown[start + heading.len()..];
    let section_end = after.find("\n## ").unwrap_or(after.len());
    let section = &after[..section_end];
    let mut blocks = Vec::new();
    let mut rest = section;
    while let Some(open) = rest.find("```sql\n") {
        let after_open = &rest[open + "```sql\n".len()..];
        let close = after_open
            .find("\n```")
            .expect("SQL block should be closed");
        blocks.push(after_open[..close].trim().to_owned());
        rest = &after_open[close + "\n```".len()..];
    }
    blocks
}

fn split_sql_statements(block: &str) -> Vec<String> {
    block
        .split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .map(str::to_owned)
        .collect()
}

/// #1529 documented repair SQL in `MIGRATION.md` executes cleanly on SQLite,
/// PostgreSQL, and SQL Server, is idempotent when run twice, keeps consumed
/// approvals intact, closes unconsumed approvals on closed runs, and unblocks
/// deleted-session purge on SQLite and PostgreSQL.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_migration_sql_repairs_stuck_open_tool_calls_idempotently() {
    let blocks =
        extract_sql_blocks_under(include_str!("../../MIGRATION.md"), "## 0.411.2 to 0.412.0:");
    assert_eq!(blocks.len(), 2, "expected detection and repair SQL blocks");
    let detection_sql = &blocks[0];
    let repair_statements = split_sql_statements(&blocks[1]);
    assert!(
        repair_statements.len() >= 3,
        "expected step, tool-call, and approval repair statements"
    );

    let fixture = PurgeFixture::new().await;

    // Case 1: closed run with an executing tool call whose approval was already consumed.
    let (consumed_wait, consumed_call_id, _) = fixture.stage_approval_wait().await;
    let consumed_session_id = consumed_wait.lease().session_id().0;
    let consumed_run_id = consumed_wait.lease().run_id().0;
    let consumed_approval_id = consumed_wait.approval_id().0;
    let view = fixture
        .approval_service
        .approval(&fixture.principal, consumed_wait.approval_id())
        .await
        .unwrap()
        .unwrap();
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
        .unwrap();
    let (binding, preview) = fixture.approval_binding(consumed_wait.lease(), consumed_call_id);
    fixture
        .approval_service
        .consume_approval(
            consumed_wait.lease(),
            consumed_wait.approval_id(),
            &binding,
            &preview,
        )
        .await
        .unwrap();
    // Simulate a pre-0.412.0 closed run leaving the executing call open.
    AiRunRecord::update_by_id(
        &fixture.database,
        &consumed_run_id,
        UpdateAiRunRecordInput {
            state: Some("recovery_required".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("lease_expired_after_start".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case 2: closed run with a waiting_approval tool call and unconsumed pending approval.
    let (pending_wait, pending_call_id, _) = fixture.stage_approval_wait().await;
    let pending_session_id = pending_wait.lease().session_id().0;
    let pending_run_id = pending_wait.lease().run_id().0;
    let pending_approval_id = pending_wait.approval_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &pending_run_id,
        UpdateAiRunRecordInput {
            state: Some("recovery_required".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("approval_wait_linkage_invalid".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case 3 (Finding 2): owner cancelled a run while `step` was hidden ->
    // `run` cancelled, `call` cancelled, `approval` revoked, `step` still open.
    let (step_open_wait, step_open_call_id, _) = fixture.stage_approval_wait().await;
    let step_open_session_id = step_open_wait.lease().session_id().0;
    let step_open_run_id = step_open_wait.lease().run_id().0;
    let step_open_approval_id = step_open_wait.approval_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &step_open_run_id,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiToolCallRecord::update_by_id(
        &fixture.database,
        &step_open_call_id.0,
        UpdateAiToolCallRecordInput {
            state: Some("cancelled".to_owned()),
            authorization_code: Some(Some("run_cancelled".to_owned())),
            completed_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &step_open_approval_id,
        UpdateAiApprovalRecordInput {
            state: Some("revoked".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case 4 (Finding 2): owner cancelled a run while `tool_call` was hidden ->
    // `run` cancelled, `step` cancelled, `approval` revoked, `call` still waiting_approval.
    let (call_open_wait, call_open_call_id, _) = fixture.stage_approval_wait().await;
    let call_open_session_id = call_open_wait.lease().session_id().0;
    let call_open_run_id = call_open_wait.lease().run_id().0;
    let call_open_approval_id = call_open_wait.approval_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &call_open_run_id,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::update_by_id(
        &fixture.database,
        &call_open_call_id.0,
        UpdateAiRunStepRecordInput {
            state: Some("cancelled".to_owned()),
            error_code: Some(Some("run_cancelled".to_owned())),
            finished_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &call_open_approval_id,
        UpdateAiApprovalRecordInput {
            state: Some("revoked".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case 5 (r3 Finding 5): 0.411.1 leftover `approval_prepared` call/step +
    // `prepared` native approval candidate on a closed run.
    let (prep_open_lease, prep_open_call_id, _) = fixture.stage_prepared_native_approval().await;
    let prep_open_session_id = prep_open_lease.session_id().0;
    let prep_open_run_id = prep_open_lease.run_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &prep_open_run_id,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Case 6 (r3 Finding 5): cancelled call/step with leftover `prepared`
    // native approval candidate on a closed run.
    let (prep_cand_lease, prep_cand_call_id, _) = fixture.stage_prepared_native_approval().await;
    let prep_cand_session_id = prep_cand_lease.session_id().0;
    let prep_cand_run_id = prep_cand_lease.run_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &prep_cand_run_id,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiToolCallRecord::update_by_id(
        &fixture.database,
        &prep_cand_call_id.0,
        UpdateAiToolCallRecordInput {
            state: Some("cancelled".to_owned()),
            authorization_code: Some(Some("native_approval_candidate_missing".to_owned())),
            completed_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::update_by_id(
        &fixture.database,
        &prep_cand_call_id.0,
        UpdateAiRunStepRecordInput {
            state: Some("cancelled".to_owned()),
            error_code: Some(Some("native_approval_candidate_missing".to_owned())),
            finished_at: Some(Some(fixture.clock.now().unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Detection query executes cleanly on all three backends and finds all 6
    // stuck rows before the repair.
    #[cfg(not(feature = "_mssql"))]
    {
        let detected_before =
            crate::seeded_rows::query_uuids(&fixture.database, detection_sql).await;
        for expected in [
            consumed_call_id.0,
            pending_call_id.0,
            step_open_call_id.0,
            call_open_call_id.0,
            prep_open_call_id.0,
            prep_cand_call_id.0,
        ] {
            assert!(
                detected_before.contains(&expected),
                "detection SQL should include {expected}, got {detected_before:?}"
            );
        }
    }
    #[cfg(feature = "_mssql")]
    crate::seeded_rows::execute(&fixture.database, detection_sql).await;

    // Execute the exact documented repair SQL twice for idempotency.
    let mut after_first = None;
    for pass in 0..2 {
        for statement in &repair_statements {
            crate::seeded_rows::execute(&fixture.database, statement).await;
        }
        let c1 = AiToolCallRecord::find_by_id(&fixture.database, &consumed_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let s1 = AiRunStepRecord::find_by_id(&fixture.database, &consumed_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let a1 = AiApprovalRecord::find_by_id(&fixture.database, &consumed_approval_id)
            .await
            .unwrap()
            .unwrap();
        let c2 = AiToolCallRecord::find_by_id(&fixture.database, &pending_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let s2 = AiRunStepRecord::find_by_id(&fixture.database, &pending_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let a2 = AiApprovalRecord::find_by_id(&fixture.database, &pending_approval_id)
            .await
            .unwrap()
            .unwrap();
        let c3 = AiToolCallRecord::find_by_id(&fixture.database, &step_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let s3 = AiRunStepRecord::find_by_id(&fixture.database, &step_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let c4 = AiToolCallRecord::find_by_id(&fixture.database, &call_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let s4 = AiRunStepRecord::find_by_id(&fixture.database, &call_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let c5 = AiToolCallRecord::find_by_id(&fixture.database, &prep_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let s5 = AiRunStepRecord::find_by_id(&fixture.database, &prep_open_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let n5 =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &prep_open_call_id.0)
                .await
                .unwrap()
                .unwrap();
        let n6 =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &prep_cand_call_id.0)
                .await
                .unwrap()
                .unwrap();

        assert_eq!(c1.state, "recovery_required", "pass {pass}");
        assert_eq!(
            c1.authorization_code.as_deref(),
            Some("lease_expired_after_start")
        );
        assert!(c1.completed_at.is_some());
        assert_eq!(s1.state, "recovery_required");
        assert!(s1.finished_at.is_some());
        assert_eq!(a1.state, "consumed", "consumed approval must stay consumed");
        assert_eq!(a1.consumed_uses, 1);

        assert_eq!(c2.state, "recovery_required", "pass {pass}");
        assert_eq!(
            c2.authorization_code.as_deref(),
            Some("approval_wait_linkage_invalid")
        );
        assert!(c2.completed_at.is_some());
        assert_eq!(s2.state, "recovery_required");
        assert!(s2.finished_at.is_some());
        assert_eq!(a2.state, "expired", "unconsumed approval must expire");
        assert_eq!(a2.consumed_uses, 0);

        assert_eq!(c3.state, "cancelled", "pass {pass}");
        assert_eq!(
            s3.state, "cancelled",
            "pass {pass}: open step must close to match cancelled call"
        );
        assert!(s3.finished_at.is_some(), "pass {pass}");

        assert_eq!(c4.state, "recovery_required", "pass {pass}");
        assert!(c4.completed_at.is_some(), "pass {pass}");
        assert_eq!(
            s4.state, "recovery_required",
            "pass {pass}: already-cancelled step must align with recovery_required call"
        );
        assert!(s4.finished_at.is_some(), "pass {pass}");

        assert_eq!(c5.state, "cancelled", "pass {pass}");
        assert_eq!(
            c5.authorization_code.as_deref(),
            Some("native_approval_abandoned"),
            "pass {pass}"
        );
        assert!(c5.completed_at.is_some(), "pass {pass}");
        assert_eq!(s5.state, "cancelled", "pass {pass}");
        assert!(s5.finished_at.is_some(), "pass {pass}");
        assert_eq!(n5.state, "abandoned", "pass {pass}");
        assert_eq!(n6.state, "abandoned", "pass {pass}");

        #[cfg(not(feature = "_mssql"))]
        {
            let detected_after =
                crate::seeded_rows::query_uuids(&fixture.database, detection_sql).await;
            assert!(
                detected_after.is_empty(),
                "pass {pass}: detection SQL must return 0 rows after repair, got {detected_after:?}"
            );
        }

        let versions = [
            c1.row_version,
            s1.row_version,
            a1.row_version,
            c2.row_version,
            s2.row_version,
            a2.row_version,
            c3.row_version,
            s3.row_version,
            c4.row_version,
            s4.row_version,
            c5.row_version,
            s5.row_version,
            n5.row_version,
            n6.row_version,
        ];
        if let Some(first_versions) = after_first {
            assert_eq!(
                versions, first_versions,
                "second pass of repair SQL must be a no-op"
            );
        } else {
            after_first = Some(versions);
        }
    }

    #[cfg(not(feature = "_mssql"))]
    {
        for session_id in [
            consumed_session_id,
            pending_session_id,
            step_open_session_id,
            call_open_session_id,
            prep_open_session_id,
            prep_cand_session_id,
        ] {
            fixture.delete_session(session_id).await;
            assert!(
                fixture.purge_to_deleted(session_id).await,
                "repaired session {session_id} should purge"
            );
        }
    }
    #[cfg(feature = "_mssql")]
    let _ = (
        consumed_session_id,
        pending_session_id,
        step_open_session_id,
        call_open_session_id,
        prep_open_session_id,
        prep_cand_session_id,
    );
}

/// #1532 documented detection and settlement SQL in `docs/recovery-and-restore.md`
/// finds only mismatched sessions on SQLite and PostgreSQL, settles idempotently
/// when run twice, and lets reconciliation + retention purge the deleted session.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_recovery_guide_sql_detects_and_settles_owner_mismatch_idempotently() {
    let blocks = extract_sql_blocks_under(
        include_str!("../../docs/recovery-and-restore.md"),
        "## Sessions whose owner differs from a run",
    );
    assert_eq!(
        blocks.len(),
        3,
        "expected SQLite detection, PostgreSQL detection, and settlement SQL blocks"
    );
    let detection_sql = if cfg!(feature = "sqlite") {
        &blocks[0]
    } else {
        &blocks[1]
    };
    let repair_template = &blocks[2];

    let fixture = PurgeFixture::new().await;
    let (mismatched_wait, _, _) = fixture.stage_approval_wait().await;
    let mismatched_session_id = mismatched_wait.lease().session_id().0;
    fixture.delete_session(mismatched_session_id).await;
    AiSessionRecord::update_by_id(
        &fixture.database,
        &mismatched_session_id,
        UpdateAiSessionRecordInput {
            owner_subject: Some("drifted-owner".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (healthy_wait, _, _) = fixture.stage_approval_wait().await;
    let healthy_session_id = healthy_wait.lease().session_id().0;
    fixture.delete_session(healthy_session_id).await;

    // Also seed a session whose run.principal_reference disagrees only on tenant_id
    // (same owner subject and kind) to verify Finding 7's tenant-mismatch detection.
    let (tenant_wait, _, _) = fixture.stage_approval_wait().await;
    let tenant_session_id = tenant_wait.lease().session_id().0;
    let tenant_run_id = tenant_wait.lease().run_id().0;
    fixture.delete_session(tenant_session_id).await;
    let mut wrong_tenant_ref = fixture.principal.reference().clone();
    wrong_tenant_ref.tenant_id = Some("other-tenant".to_owned());
    AiRunRecord::update_by_id(
        &fixture.database,
        &tenant_run_id,
        UpdateAiRunRecordInput {
            principal_reference: Some(serde_json::to_value(&wrong_tenant_ref).unwrap()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let detect = || crate::seeded_rows::query_uuids(&fixture.database, detection_sql);

    let mut detected = detect().await;
    detected.sort();
    let mut expected_detected = vec![mismatched_session_id, tenant_session_id];
    expected_detected.sort();
    assert_eq!(
        detected, expected_detected,
        "detection query must find both subject-mismatched and tenant-mismatched sessions"
    );

    let repair_sql = repair_template
        .replace("<session_id>", &mismatched_session_id.to_string())
        .replace("<verified_owner_principal_kind>", "user")
        .replace("<verified_owner_subject>", fixture.principal.subject());
    let repair_statements = split_sql_statements(&repair_sql);
    assert_eq!(repair_statements.len(), 1);

    // Run twice for idempotency.
    let mut after_first = None;
    for _ in 0..2 {
        crate::seeded_rows::execute(&fixture.database, &repair_statements[0]).await;
        let session = AiSessionRecord::find_by_id(&fixture.database, &mismatched_session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(session.owner_principal_kind, "user");
        assert_eq!(session.owner_subject, fixture.principal.subject());
        if let Some(first_version) = after_first {
            assert_eq!(
                session.row_version, first_version,
                "second pass of settlement SQL must be a no-op"
            );
        } else {
            after_first = Some(session.row_version);
        }
    }

    assert_eq!(
        detect().await,
        vec![tenant_session_id],
        "only the unsettled tenant-mismatched session should remain detected after settling the drifted session"
    );

    let rec = fixture
        .reconciler(16)
        .reconcile_waits("settled-owner-worker")
        .await
        .unwrap();
    assert_eq!(rec.cancelled_expired, 2, "{rec:?}");
    assert_eq!(
        rec.skipped, 1,
        "unsettled tenant-mismatched wait must remain skipped: {rec:?}"
    );
    fixture.ensure_retention_policy().await;
    let retention = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
        AiSessionRetentionLimits::default(),
    );
    for _ in 0..8 {
        let report = retention.prune_session_content(None).await.unwrap();
        assert_eq!(
            report.sessions_failed, 1,
            "only the unsettled tenant-mismatched session should fail retention: {report:?}"
        );
    }
    for session_id in [mismatched_session_id, healthy_session_id] {
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            session.state, "deleted",
            "settled/healthy session {session_id} must purge to deleted"
        );
        assert!(session.title.is_empty());
    }
    let tenant_after = AiSessionRecord::find_by_id(&fixture.database, &tenant_session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tenant_after.state, "deleting",
        "unsettled tenant-mismatched session must remain refused"
    );
}
