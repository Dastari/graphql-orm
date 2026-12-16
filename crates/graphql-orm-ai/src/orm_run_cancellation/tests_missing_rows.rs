//! Backend-parity tests for owner run cancellation when linked rows are missing
//! or hidden (#1530).

use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, Clock as _,
    CurrentPrincipalResolver, FixedClock, MfaAcceptance, PrincipalReference, RecentMfaPolicy,
    ResolvedPrincipal, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::{OrmSchemaModule as _, TransactionMode};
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
    AiApprovalWaitPolicyContext, AiApprovalWaitPolicyDecision, AiApprovalWaitReconciliationLimits,
    AiApprovalWaitReconciliationPolicy, AiCanonicalActionPreview, AiContentProtectionMode,
    AiContentProtectionPolicy, AiContentProtectionPolicyResolver, AiDisclosureRule,
    AiDisclosureSchema, AiDisclosureShape, AiError, AiOrmBackend, AiRequestedApproval,
    AiRunCancellationHub, AiRunCancellationLimits, AiRunCancellationService as _, AiRunId,
    AiRunLease, AiRunServiceLimits, AiScope, AiSessionAction, AiSessionId, AiToolCallId,
    AiToolCatalog, AiToolDescriptor, AiToolOperationKind, AiToolRisk, CancelAiRunInput,
    DecideAiApprovalInput, GraphqlExecutionTargetId, GraphqlOperationContract,
    OrmAiApprovalService, OrmAiApprovalWaitReconciliationService, OrmAiRunCancellationService,
    OrmAiRunService, ToolMaturity,
};
#[cfg(not(feature = "_mssql"))]
use crate::{
    AiSessionRetentionLimits, AiSessionRetentionService as _, AiSessionService as _,
    OrmAiSessionRetentionService, OrmAiSessionService,
};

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

struct AllowAccess;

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

struct Protection(AiScope);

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

struct ContinueWaiting;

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

struct ParityFixture {
    database: Database<AiOrmBackend>,
    run_service: OrmAiRunService,
    approval_service: OrmAiApprovalService,
    reconciliation_service: OrmAiApprovalWaitReconciliationService,
    clock: Arc<FixedClock>,
    principal: AuthPrincipal,
    scope: AiScope,
    now: OffsetDateTime,
    operation: GraphqlOperationContract,
    tool_fingerprint: String,
    #[cfg(not(feature = "sqlite"))]
    _server: crate::durable_database::OwnedServer,
}

impl ParityFixture {
    async fn new() -> Self {
        #[cfg(feature = "sqlite")]
        let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
            .await
            .expect("in-memory SQLite should open");
        #[cfg(not(feature = "sqlite"))]
        let (server, database) = crate::durable_database::owned_database()
            .await
            .expect("owned database is required for cancellation parity");
        let module = crate::AiSchemaModule;
        let plan = database
            .schema()
            .plan_migration_to_entities(
                "ai-cancel-missing-v1",
                "AI cancel missing rows parity",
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
            AuthUser::new("cancel-owner".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default().with_assurance(assurance))
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                    tenant_id: Some("tenant-cancel".to_owned()),
                    auth_time: Some(now.unix_timestamp()),
                    amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                    acr: Some("urn:test:loa:2".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        let scope = AiScope::new("tenant", "tenant-cancel").with_tenant_id("tenant-cancel");
        let clock = Arc::new(FixedClock::new(now));
        let run_limits =
            AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8).unwrap();
        let run_service = OrmAiRunService::new(database.clone(), clock.clone(), run_limits);
        let disclosure = AiDisclosureSchema::new(
            "cancel-result-v1",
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
            resolver.clone(),
            Arc::new(AllowApprovals),
            Arc::new(catalog),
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
            resolver,
            Arc::new(ContinueWaiting),
            Arc::new(Protection(scope.clone())),
            Arc::new(crate::DatabaseManagedContentProtector),
            clock.clone(),
        )
        .with_limits(
            AiApprovalWaitReconciliationLimits::new(
                Duration::minutes(5),
                Duration::days(3_650),
                16,
            )
            .unwrap(),
        );
        Self {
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
            #[cfg(not(feature = "sqlite"))]
            _server: server,
        }
    }

    fn cancellation_service(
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
            Arc::new(AiRunCancellationHub::default()),
        )
    }

    fn approval_binding(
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

    async fn stage_wait(&self) -> (AiRequestedApproval, AiToolCallId, Uuid, Uuid) {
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
                title: "Cancel parity test".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: self.now.unix_timestamp(),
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
                next_attempt_at: Some(self.now.unix_timestamp()),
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
            .claim_next("cancel-worker")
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
                provider_model: "cancel-test".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "cancel-pricing-v1".to_owned(),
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
                idempotency_key: format!("cancel-turn-{}", lease.run_id().0),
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
            "cancel-test",
            Some("cancel-response-1"),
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
                    provider_model: "cancel-test".to_owned(),
                    provider_response_id: Some("cancel-response-1".to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: budget.id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: Vec::new(),
                },
            )
            .await
            .unwrap();
        let tool_call_id = AiToolCallId::new();
        self.run_service
            .begin_tool_call(
                &lease,
                PreparedToolCallStart {
                    awaits_approval: true,
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: tool_call_id.0,
                    provider_call_key: format!("cancel-call-key-{}", tool_call_id.0),
                    provider_call_id: format!("cancel-call-{}", tool_call_id.0),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "cancel-test".to_owned(),
                    provider_response_id: Some("cancel-response-1".to_owned()),
                    budget_reservation_id: budget.id,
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
                    risk: "high_impact".to_owned(),
                    idempotency_key: Some(tool_call_id.0.to_string()),
                    correlation_id: "cancel-correlation".to_owned(),
                    causation_id: "cancel-causation".to_owned(),
                    delegation_reference: None,
                    started_event: None,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: self.principal.subject().to_owned(),
                    expected_scope_kind: self.scope.kind.clone(),
                    expected_scope_id: self.scope.id.clone(),
                    expected_tenant_id: self.scope.tenant_id.clone(),
                },
            )
            .await
            .unwrap();
        let (binding, preview) = self.approval_binding(&lease, tool_call_id);
        let requested = self
            .approval_service
            .request_approval(
                &lease,
                binding,
                preview,
                self.now + Duration::hours(2),
                false,
            )
            .await
            .unwrap();
        (requested, tool_call_id, budget.id, checkpoint_id)
    }

    async fn missing_row_audits(&self, run_id: Uuid) -> Vec<AiAuditEventRecord> {
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let rows = tx
                        .query::<AiAuditEventRecord>()
                        .filter(AiAuditEventRecordWhereInput {
                            action: Some(StringFilter {
                                eq: Some("ai.run.cancel.linked_row_missing".to_owned()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(100)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok(rows
                        .into_iter()
                        .filter(|audit| audit.causation_id.as_deref() == Some(&run_id.to_string()))
                        .collect())
                })
            })
            .await
            .unwrap()
    }
}

#[cfg(not(feature = "_mssql"))]
async fn purge_deleted_session(fixture: &ParityFixture, session_id: Uuid) -> bool {
    let scope_key = crate::ai_scope_key(&fixture.scope);
    if AiRetentionPolicyRecord::query(fixture.database.pool())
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
            &fixture.database,
            CreateAiRetentionPolicyRecordInput {
                scope_key: Some(scope_key),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                tenant_id: fixture.scope.tenant_id.clone(),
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
    let sessions = OrmAiSessionService::new(
        fixture.database.clone(),
        Arc::new(AllowAccess),
        Arc::new(Protection(fixture.scope.clone())),
        Arc::new(crate::DatabaseManagedContentProtector),
    )
    .with_clock(fixture.clock.clone());
    assert!(
        sessions
            .delete_session(&fixture.principal, AiSessionId(session_id))
            .await
            .unwrap()
    );
    let retention = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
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
        let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .unwrap()
            .unwrap();
        if session.state == "deleted" && session.title.is_empty() {
            return true;
        }
    }
    false
}

/// Owner cancellation closes a waiting run and every visible linked row even
/// when any linked row (approval, step, tool call, budget reservation, or
/// latest checkpoint) is missing, and records what was missing.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_owner_cancellation_closes_wait_when_linked_row_is_missing() {
    let fixture = ParityFixture::new().await;
    let cases = [
        "approval",
        "step",
        "tool_call",
        "budget_reservation",
        "latest_checkpoint",
    ]
    .into_iter()
    .flat_map(|missing| [(missing, true), (missing, false)]);
    for (missing, evidence_kept) in cases {
        let (requested, tool_call_id, budget_id, checkpoint_id) = fixture.stage_wait().await;
        let run_id = requested.lease().run_id().0;
        let session_id = requested.lease().session_id().0;
        let approval_id = requested.approval_id().0;
        // The unconsumed approval leaves the run's own evidence that no
        // consequential call started, which settles the cancellation whatever
        // rows are missing. A run of an earlier version has none, so its rows
        // decide and a missing one leaves the effect uncertain.
        if !evidence_kept {
            crate::seeded_rows::execute(
                &fixture.database,
                &format!(
                    "UPDATE graphql_orm_ai_runs SET effect_free_generation = NULL WHERE id = '{run_id}'"
                ),
            )
            .await;
        }
        let hidden = HiddenRows::default();
        match missing {
            "approval" => hidden.hide("AiApprovalRecord", approval_id),
            "step" => hidden.hide("AiRunStepRecord", tool_call_id.0),
            "tool_call" => hidden.hide("AiToolCallRecord", tool_call_id.0),
            "budget_reservation" => hidden.hide("AiBudgetReservationRecord", budget_id),
            "latest_checkpoint" => hidden.hide("AiRunCheckpointRecord", checkpoint_id),
            _ => unreachable!(),
        }
        let cancellation = fixture.cancellation_service(hidden.guard(&fixture.database));
        let request_id = Uuid::new_v4();
        let view = cancellation
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: request_id,
                },
            )
            .await
            .unwrap_or_else(|error| panic!("cancel with missing {missing} failed: {error:?}"));
        assert_eq!(view.state, "cancelled", "{missing}");

        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "cancelled", "{missing}");
        assert_eq!(
            run.error_code.as_deref(),
            Some(if evidence_kept {
                "owner_cancelled"
            } else {
                "owner_cancelled_effect_uncertain"
            }),
            "{missing}, evidence kept: {evidence_kept}"
        );

        let call = AiToolCallRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &tool_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
            .await
            .unwrap()
            .unwrap();
        if missing != "tool_call" {
            assert_eq!(call.state, "cancelled", "{missing}");
            assert!(call.completed_at.is_some(), "{missing}");
        }
        if missing != "step" {
            assert_eq!(step.state, "cancelled", "{missing}");
            assert!(step.finished_at.is_some(), "{missing}");
        }
        if missing != "approval" {
            assert_eq!(approval.state, "revoked", "{missing}");
        }

        let audits = fixture.missing_row_audits(run_id).await;
        match missing {
            "approval" => {
                assert_eq!(audits.len(), 1, "{missing}: {audits:?}");
                assert_eq!(audits[0].resource_kind, "ai_approval");
                assert_eq!(audits[0].resource_reference, approval_id.to_string());
                assert_eq!(audits[0].reason_code, "owner_cancelled_approval_missing");
            }
            "step" => {
                assert_eq!(audits.len(), 1, "{missing}: {audits:?}");
                assert_eq!(audits[0].resource_kind, "ai_run_step");
                assert_eq!(audits[0].resource_reference, tool_call_id.0.to_string());
                assert_eq!(audits[0].reason_code, "owner_cancelled_run_step_missing");
            }
            "tool_call" => {
                assert_eq!(audits.len(), 1, "{missing}: {audits:?}");
                assert_eq!(audits[0].resource_kind, "ai_tool_call");
                assert_eq!(audits[0].resource_reference, tool_call_id.0.to_string());
                assert_eq!(audits[0].reason_code, "owner_cancelled_tool_call_missing");
            }
            "latest_checkpoint" => {
                assert_eq!(audits.len(), 1, "{missing}: {audits:?}");
                assert_eq!(audits[0].resource_kind, "ai_run_checkpoint");
                assert_eq!(audits[0].resource_reference, checkpoint_id.to_string());
                assert_eq!(audits[0].reason_code, "owner_cancelled_checkpoint_missing");
            }
            "budget_reservation" => {
                assert!(audits.is_empty(), "{missing}: {audits:?}");
            }
            _ => unreachable!(),
        }

        // Idempotent replay with the same client_request_id succeeds.
        let replay = cancellation
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: request_id,
                },
            )
            .await
            .unwrap();
        assert_eq!(replay.state, "cancelled", "{missing}");
    }

    // Also cover a missing attempt row on a running leased run.
    let session_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            tenant_id: fixture.scope.tenant_id.clone(),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            title: "missing-attempt-cancel".to_owned(),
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
    .unwrap();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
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
    .unwrap();
    let lease = fixture
        .run_service
        .claim_next("cancel-worker-attempt")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.run_service.start(&lease).await.unwrap();
    let hidden = HiddenRows::default();
    hidden.hide("AiRunAttemptRecord", lease.attempt_id());
    let cancellation = fixture.cancellation_service(hidden.guard(&fixture.database));
    let view = cancellation
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("cancel with missing attempt should succeed");
    assert_eq!(view.state, "cancelled");
    let run = AiRunRecord::find_by_id(&fixture.database, &lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "cancelled");
    let audits = fixture.missing_row_audits(lease.run_id().0).await;
    assert_eq!(audits.len(), 1, "attempt: {audits:?}");
    assert_eq!(audits[0].resource_kind, "ai_run_attempt");
    assert_eq!(audits[0].resource_reference, lease.attempt_id().to_string());
    assert_eq!(audits[0].reason_code, "owner_cancelled_attempt_missing");
}

/// When a row was only hidden during owner cancellation and later becomes
/// visible again, nothing can decide, claim, or consume it.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_owner_cancellation_with_hidden_row_stays_closed_when_row_reappears() {
    let fixture = ParityFixture::new().await;
    for (missing, pre_approved) in [
        ("approval", false),
        ("approval", true),
        ("step", false),
        ("tool_call", true),
        ("latest_checkpoint", true),
    ] {
        let (requested, tool_call_id, _, checkpoint_id) = fixture.stage_wait().await;
        let run_id = requested.lease().run_id().0;
        let session_id = requested.lease().session_id().0;
        let approval_id = requested.approval_id().0;
        if pre_approved {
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
        }
        let hidden = HiddenRows::default();
        match missing {
            "approval" => hidden.hide("AiApprovalRecord", approval_id),
            "step" => hidden.hide("AiRunStepRecord", tool_call_id.0),
            "tool_call" => hidden.hide("AiToolCallRecord", tool_call_id.0),
            "latest_checkpoint" => hidden.hide("AiRunCheckpointRecord", checkpoint_id),
            _ => unreachable!(),
        }
        let cancellation = fixture.cancellation_service(hidden.guard(&fixture.database));
        cancellation
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap_or_else(|error| {
                panic!("cancel with hidden {missing} (approved={pre_approved}) failed: {error:?}")
            });

        // Row becomes visible again.
        hidden.show_all();

        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
            .await
            .unwrap()
            .unwrap();
        if !pre_approved {
            let decided = fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id: approval.id,
                        decision: AiApprovalDecision::Approve,
                        expected_version: approval.row_version,
                    },
                )
                .await;
            assert!(
                matches!(
                    decided,
                    Err(AiError::InvalidInput(ref msg)) if msg == crate::AI_APPROVAL_RUN_NOT_WAITING
                ),
                "{missing}: reappearing pending approval must not be decided: {decided:?}"
            );
        } else {
            // Approved handoff must never claim the cancelled run; it expires
            // the approval instead.
            assert!(
                fixture
                    .run_service
                    .claim_next_approved("after-cancel-reappear")
                    .await
                    .unwrap()
                    .is_none(),
                "{missing}: reappearing approved wait must not be claimed"
            );
            let after_claim = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(after_claim.state.as_str(), "revoked" | "expired"),
                "{missing}: approval should be closed, got {}",
                after_claim.state
            );
            assert_eq!(after_claim.consumed_uses, 0, "{missing}");
            let (binding, preview) = fixture.approval_binding(requested.lease(), tool_call_id);
            assert!(
                fixture
                    .approval_service
                    .consume_approval(
                        requested.lease(),
                        requested.approval_id(),
                        &binding,
                        &preview
                    )
                    .await
                    .is_err(),
                "{missing}: reappearing approval must never be consumed"
            );
        }
        let report = fixture
            .reconciliation_service
            .reconcile_waits("after-cancel-reappear")
            .await
            .unwrap();
        assert_eq!(report.still_waiting, 0, "{missing}: {report:?}");
    }
}

/// On SQLite and PostgreSQL, cancelling a wait whose approval or step row was
/// actually deleted still allows retention to purge the deleted session.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_purges_after_owner_cancel_with_deleted_linked_row() {
    let fixture = ParityFixture::new().await;
    for missing in ["approval", "step", "tool_call", "budget_reservation"] {
        let (requested, tool_call_id, budget_id, _) = fixture.stage_wait().await;
        let run_id = requested.lease().run_id().0;
        let session_id = requested.lease().session_id().0;
        let approval_id = requested.approval_id().0;
        match missing {
            "approval" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!("DELETE FROM graphql_orm_ai_approvals WHERE id = '{approval_id}'"),
                )
                .await;
            }
            "step" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
                        tool_call_id.0
                    ),
                )
                .await;
            }
            "tool_call" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_tool_calls WHERE id = '{}'",
                        tool_call_id.0
                    ),
                )
                .await;
            }
            "budget_reservation" => {
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_budget_reservations WHERE id = '{budget_id}'"
                    ),
                )
                .await;
            }
            _ => unreachable!(),
        }
        let cancellation = fixture.cancellation_service(fixture.database.clone());
        cancellation
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("cancel with deleted {missing} failed: {error:?}"));
        assert!(
            purge_deleted_session(&fixture, session_id).await,
            "{missing}: deleted session should purge after owner cancellation"
        );
    }
}
