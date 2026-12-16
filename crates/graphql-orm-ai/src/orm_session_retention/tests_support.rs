use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{
    ApplyOptions, ConditionalUpdateOutcome, OrmSchemaModule, TransactionMode,
};
use graphql_orm::prelude::SqliteBackend;
use graphql_orm_storage::StorageByteStream;
use time::OffsetDateTime;
use uuid::Uuid;

use super::validation::{tool_call_result_required, tool_call_state_is_terminal};
use crate::persistence::*;
use crate::{
    AiAttachmentAcceptancePolicy, AiAttachmentCandidate, AiAttachmentScanReport,
    AiAttachmentScanRequest, AiAttachmentScanner, AiError, AiRunState, AiScope,
};

pub(super) struct AllowAll;

#[async_trait]
impl crate::AiAccessPolicy for AllowAll {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _action: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("retention-test", "v1")
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        _session_id: crate::AiSessionId,
        _action: crate::AiSessionAction,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::allow("retention-test", "v1")
    }
}

pub(super) struct ProtectionPolicy;

#[async_trait]
impl crate::AiContentProtectionPolicyResolver for ProtectionPolicy {
    async fn resolve(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<crate::AiContentProtectionPolicy, AiError> {
        Ok(crate::AiContentProtectionPolicy {
            scope: scope.clone(),
            mode: crate::AiContentProtectionMode::DatabaseManaged,
            key_policy_reference: None,
            version: 1,
            ready: true,
        })
    }
}

pub(super) struct UnusedScanner;

#[async_trait]
impl AiAttachmentScanner for UnusedScanner {
    async fn scan(
        &self,
        _request: &AiAttachmentScanRequest,
        _body: StorageByteStream,
    ) -> Result<AiAttachmentScanReport, AiError> {
        Err(AiError::PersistenceFailed)
    }
}

pub(super) struct DenyAttachmentAcceptance;

#[async_trait]
impl AiAttachmentAcceptancePolicy for DenyAttachmentAcceptance {
    async fn authorize(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        _candidate: &AiAttachmentCandidate,
    ) -> crate::AiAccessDecision {
        crate::AiAccessDecision::deny("unused", "unused")
    }
}

pub(super) fn principal() -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new("retention-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("retention".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

pub(super) async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-session-retention-test-v1",
            "AI session retention test",
            module.entities(),
        )
        .await
        .expect("retention schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("retention schema should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    database
}

pub(super) fn now() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(2_000_000_000)
        .expect("fixed retention time should validate")
}

pub(super) async fn seed_policy(database: &Database<SqliteBackend>, scope: &AiScope) {
    seed_policy_with_message_retention(database, scope, Some(60)).await;
}

pub(super) async fn seed_policy_with_message_retention(
    database: &Database<SqliteBackend>,
    scope: &AiScope,
    message_retention_seconds: Option<i64>,
) {
    AiRetentionPolicyRecord::insert(
        database,
        CreateAiRetentionPolicyRecordInput {
            scope_key: Some(crate::ai_scope_key(scope)),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            tenant_id: scope.tenant_id.clone(),
            message_retention_seconds,
            delta_retention_seconds: 60,
            raw_payload_retention_seconds: 60,
            audit_retention_seconds: 60,
            deleted_content_purge_seconds: 60,
            provider_file_delete_required: true,
            inbox_event_retention_seconds: Some(60),
            inbox_minimum_events: Some(1),
        },
    )
    .await
    .expect("retention policy should seed");
}

pub(super) async fn set_provider_file_delete_required(
    database: &Database<SqliteBackend>,
    scope: &AiScope,
    required: bool,
) {
    let scope_key = crate::ai_scope_key(scope);
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let policies = tx
                    .query::<AiRetentionPolicyRecord>()
                    .filter(AiRetentionPolicyRecordWhereInput {
                        scope_key: Some(StringFilter {
                            eq: Some(scope_key),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                if policies.len() != 1 {
                    return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                }
                let policy = &policies[0];
                let outcome = tx
                    .compare_and_swap::<AiRetentionPolicyRecord>(
                        &policy.id,
                        policy.row_version,
                        AiRetentionPolicyRecordWhereInput::default(),
                        UpdateAiRetentionPolicyRecordInput {
                            provider_file_delete_required: Some(required),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("provider-file retention setting should update");
}

pub(super) async fn mark_session_deleting(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    seconds_ago: i64,
) {
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let session = tx
                    .find_by_id::<AiSessionRecord>(&session_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let outcome = tx
                    .compare_and_swap::<AiSessionRecord>(
                        &session.id,
                        session.row_version,
                        AiSessionRecordWhereInput::default(),
                        UpdateAiSessionRecordInput {
                            state: Some("deleting".to_owned()),
                            deleted_at: Some(Some(now().unix_timestamp() - seconds_ago)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("test session should enter deleting state");
}

pub(super) async fn seed_session(database: &Database<SqliteBackend>, scope: &AiScope) -> Uuid {
    let id = Uuid::new_v4();
    AiSessionRecord::insert(
        database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "retention-user".to_owned(),
            tenant_id: scope.tenant_id.clone(),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            title: "Retention test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 3,
            message_head: 1,
            last_activity_at: now().unix_timestamp() - 120,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("session should seed");
    id
}

pub(super) async fn seed_empty_session(
    database: &Database<SqliteBackend>,
    scope: &AiScope,
) -> Uuid {
    let id = Uuid::new_v4();
    AiSessionRecord::insert(
        database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "retention-user".to_owned(),
            tenant_id: scope.tenant_id.clone(),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            title: "Empty retention test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: now().unix_timestamp() - 120,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("empty session should seed");
    id
}

pub(super) async fn seed_run_record(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    state: &str,
) {
    AiRunRecord::insert(
        database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::json!({"test": true}),
            state: state.to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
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
    .expect("run should seed");
}

pub(super) async fn seed_purged_adopted_waiter(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    index: usize,
) -> (Uuid, Uuid) {
    let run_id = Uuid::new_v4();
    let call_id = Uuid::new_v4();
    let waiter_id = Uuid::new_v4();
    let adoption_id = Uuid::new_v4();
    seed_run_record(database, session_id, run_id, AiRunState::Completed.as_str()).await;
    AiRunStepRecord::insert(
        database,
        CreateAiRunStepRecordInput {
            id: call_id,
            run_id,
            step_index: 0,
            step_kind: "subscription_wait".to_owned(),
            state: "completed".to_owned(),
            lease_generation: 0,
            started_at: Some(now().unix_timestamp() - 100),
            finished_at: Some(now().unix_timestamp() - 90),
            error_code: None,
        },
    )
    .await
    .expect("subscription step should seed");
    AiToolCallRecord::insert(
        database,
        CreateAiToolCallRecordInput {
            id: call_id,
            run_id,
            provider_call_key: format!("retention-wait:{call_id}"),
            provider_call_id: format!("provider-{call_id}"),
            provider_kind: Some("mock".to_owned()),
            provider_model: Some("retention-test".to_owned()),
            provider_response_id: Some(format!("response-{call_id}")),
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "test.subscription_wait".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: None,
            argument_hash: "argument-hash".to_owned(),
            protected_result: None,
            protected_result_source: None,
            payload_purged_at: Some(now().unix_timestamp() - 80),
            risk: "read_only".to_owned(),
            authorization_code: Some("allowed".to_owned()),
            authorization_policy_version: Some("policy-v1".to_owned()),
            authorization_state_digest: Some("auth-state".to_owned()),
            disclosure_schema_fingerprint: Some("disclosure-fingerprint".to_owned()),
            result_classification: Some("internal".to_owned()),
            result_egress_decision_id: None,
            result_egress_manifest_hash: None,
            application_audit_ref: None,
            approval_id: None,
            idempotency_key: Some(call_id.to_string()),
            correlation_id: Some(format!("wait-correlation-{index}")),
            causation_id: Some(format!("wait-causation-{index}")),
            delegation_reference: None,
            lease_generation: 0,
            state: "completed".to_owned(),
            completed_at: Some(now().unix_timestamp() - 90),
        },
    )
    .await
    .expect("purged subscription tool call should seed");
    let source_checkpoint_id = Uuid::new_v4();
    let parked_checkpoint_id = Uuid::new_v4();
    AiSubscriptionWaiterRecord::insert(
        database,
        CreateAiSubscriptionWaiterRecordInput {
            id: waiter_id,
            run_id,
            session_id,
            tool_call_id: call_id,
            source_attempt_id: Uuid::new_v4(),
            source_lease_generation: 1,
            source_checkpoint_id,
            source_checkpoint_fingerprint: format!("source-checkpoint-{index}"),
            parked_checkpoint_id,
            parked_checkpoint_fingerprint: format!("parked-checkpoint-{index}"),
            owner_principal_kind: "user".to_owned(),
            owner_subject: "retention-user".to_owned(),
            principal_reference: serde_json::json!({"test": true}),
            principal_reference_fingerprint: "principal-fingerprint".to_owned(),
            scope_key: "tenant:retention:retention".to_owned(),
            scope_kind: "tenant".to_owned(),
            scope_id: "retention".to_owned(),
            tenant_id: Some("retention".to_owned()),
            target_id: "retention-target".to_owned(),
            source_id: "retention-source".to_owned(),
            source_registration_fingerprint: "source-registration".to_owned(),
            semantic_catalog_fingerprint: "semantic-catalog".to_owned(),
            operation_fingerprint: "operation".to_owned(),
            target_schema_fingerprint: "target-schema".to_owned(),
            capability_fingerprint: "capability".to_owned(),
            plan_fingerprint: "plan".to_owned(),
            compiled_descriptor_fingerprint: "compiled-descriptor".to_owned(),
            operation_name: "RetentionSubscription".to_owned(),
            operation_document_hash: "operation-document".to_owned(),
            result_projection_fingerprint: "result-projection".to_owned(),
            disclosure_schema_fingerprint: "disclosure-schema".to_owned(),
            variables_fingerprint: "variables".to_owned(),
            condition_fingerprint: "condition".to_owned(),
            waiter_fingerprint: format!("waiter-{index}"),
            protected_request: None,
            cursor_fingerprint: format!("cursor-{index}"),
            protected_cursor: None,
            events_examined: 1,
            maximum_events: 1,
            expires_at: now().unix_timestamp() - 60,
            state: "adopted".to_owned(),
            claim_owner: None,
            claim_generation: 1,
            claim_expires_at: None,
            claim_failure_kinds: 0,
        },
    )
    .await
    .expect("adopted waiter should seed");
    AiSubscriptionWaitAdoptionRecord::insert(
        database,
        CreateAiSubscriptionWaitAdoptionRecordInput {
            id: adoption_id,
            waiter_id,
            run_id,
            tool_call_id: call_id,
            outcome_kind: "matched".to_owned(),
            source_event_fingerprint: Some(format!("event-{index}")),
            cursor_fingerprint: format!("cursor-{index}"),
            outcome_fingerprint: format!("outcome-{index}"),
            checkpoint_fingerprint: format!("adoption-checkpoint-{index}"),
            protected_outcome: None,
            state: "consumed".to_owned(),
            queued_at: now().unix_timestamp() - 90,
            claimed_attempt_id: Some(Uuid::new_v4()),
            claimed_lease_generation: Some(2),
            consumed_at: Some(now().unix_timestamp() - 80),
        },
    )
    .await
    .expect("consumed adoption should seed");
    (waiter_id, adoption_id)
}

pub(super) async fn seed_message(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_state: &str,
    with_attachment: bool,
) -> (Uuid, Uuid) {
    let message_id = Uuid::new_v4();
    let run_id = Uuid::new_v4();
    AiRunRecord::insert(
        database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id: message_id,
            principal_reference: serde_json::json!({"test": true}),
            state: run_state.to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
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
    .expect("run should seed");
    AiMessageRecord::insert(
        database,
        CreateAiMessageRecordInput {
            id: message_id,
            session_id,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some("retention-user".to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("test-content-hash".to_owned()),
            run_id: Some(run_id),
            provider_kind: None,
            provider_model: None,
            protected_preview: Some(serde_json::json!({"protected": "preview"})),
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(now().unix_timestamp() - 120),
            content_purged_at: None,
        },
    )
    .await
    .expect("message should seed");
    AiMessageBlockRecord::insert(
        database,
        CreateAiMessageBlockRecordInput {
            id: Uuid::new_v4(),
            message_id,
            block_index: 0,
            block_kind: "text".to_owned(),
            protected_content: serde_json::json!({"protected": "content"}),
            byte_count: 7,
            line_count: 1,
        },
    )
    .await
    .expect("message block should seed");
    if with_attachment {
        AiAttachmentRecord::insert(
            database,
            CreateAiAttachmentRecordInput {
                id: Uuid::new_v4(),
                owner_principal_kind: "user".to_owned(),
                owner_subject: "retention-user".to_owned(),
                session_id,
                message_id: Some(message_id),
                blob_reference: Some("opaque:test".to_owned()),
                quarantine_blob_reference: None,
                safe_filename: "retained.txt".to_owned(),
                declared_mime: Some("text/plain".to_owned()),
                detected_mime: Some("text/plain".to_owned()),
                expected_byte_count: Some(7),
                byte_count: Some(7),
                sha256: Some("0".repeat(64)),
                upload_token_hash: None,
                upload_expires_at: None,
                quarantine_state: "released".to_owned(),
                scan_state: "clean".to_owned(),
                processing_state: "ready".to_owned(),
                processing_expires_at: None,
                cleanup_generation: None,
                cleanup_lease_expires_at: None,
                cleanup_retry_count: None,
                cleanup_next_attempt_at: None,
                scanner_version: Some("test".to_owned()),
                acceptance_policy_version: Some("test".to_owned()),
                rejection_code: None,
                finalized_at: Some(now().unix_timestamp() - 120),
                deleted_at: None,
            },
        )
        .await
        .expect("attachment should seed");
    }
    (message_id, run_id)
}

pub(super) async fn seed_proposal(
    database: &Database<SqliteBackend>,
    scope: &AiScope,
    session_id: Uuid,
    run_id: Uuid,
    state: &str,
    expires_at: Option<i64>,
    with_item: bool,
) -> (Uuid, Option<Uuid>) {
    let proposal_id = Uuid::new_v4();
    AiProposalRecord::insert(
        database,
        CreateAiProposalRecordInput {
            id: proposal_id,
            session_id,
            run_id,
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            proposal_type: "test.retention".to_owned(),
            schema_version: "v1".to_owned(),
            item_count: i64::from(with_item),
            protected_payload: Some(serde_json::json!({"protected": "proposal"})),
            source_references: Some(serde_json::json!([{"kind": "message"}])),
            payload_purged_at: None,
            state: state.to_owned(),
            created_by_subject: "retention-user".to_owned(),
            reviewed_by_subject: (state != "pending_review")
                .then(|| "retention-reviewer".to_owned()),
            applied_resource_ref: None,
            application_audit_ref: None,
            reviewed_at: (state != "pending_review").then_some(now().unix_timestamp() - 90),
            expires_at,
        },
    )
    .await
    .expect("proposal should seed");
    let item_id = with_item.then(Uuid::new_v4);
    if let Some(item_id) = item_id {
        AiProposalItemRecord::insert(
            database,
            CreateAiProposalItemRecordInput {
                id: item_id,
                proposal_id,
                item_index: 0,
                stable_path: "/title".to_owned(),
                protected_suggested_value: Some(serde_json::json!("suggested")),
                protected_rationale: Some(serde_json::json!("reason")),
                source_references: Some(serde_json::json!([{"kind": "message"}])),
                review_decision: Some("accepted".to_owned()),
                protected_review_value: Some(serde_json::json!("reviewed")),
            },
        )
        .await
        .expect("proposal item should seed");
    }
    (proposal_id, item_id)
}

pub(super) async fn seed_tool_call(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    call_state: &str,
    approval_state: Option<&str>,
) -> (Uuid, Option<Uuid>) {
    seed_tool_call_completed_seconds_ago(
        database,
        session_id,
        run_id,
        call_state,
        approval_state,
        90,
    )
    .await
}

pub(super) async fn seed_tool_call_completed_seconds_ago(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    call_state: &str,
    approval_state: Option<&str>,
    completed_seconds_ago: i64,
) -> (Uuid, Option<Uuid>) {
    let call_id = Uuid::new_v4();
    let approval_id = approval_state.map(|_| Uuid::new_v4());
    let call_is_terminal = tool_call_state_is_terminal(call_state);
    AiRunStepRecord::insert(
        database,
        CreateAiRunStepRecordInput {
            id: call_id,
            run_id,
            step_index: 0,
            step_kind: "application_tool".to_owned(),
            state: call_state.to_owned(),
            lease_generation: 0,
            started_at: Some(now().unix_timestamp() - completed_seconds_ago - 10),
            finished_at: call_is_terminal.then_some(now().unix_timestamp() - completed_seconds_ago),
            error_code: (call_state != "completed").then(|| "test_outcome".to_owned()),
        },
    )
    .await
    .expect("tool step should seed");
    AiToolCallRecord::insert(
        database,
        CreateAiToolCallRecordInput {
            id: call_id,
            run_id,
            provider_call_key: format!("retention:{call_id}"),
            provider_call_id: format!("provider-{call_id}"),
            provider_kind: Some("mock".to_owned()),
            provider_model: Some("retention-test".to_owned()),
            provider_response_id: Some("retention-response".to_owned()),
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "test.read".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: Some(serde_json::json!({"protected": "arguments"})),
            argument_hash: "argument-hash".to_owned(),
            protected_result: tool_call_result_required(call_state)
                .then(|| serde_json::json!({"protected": "result"})),
            protected_result_source: None,
            payload_purged_at: None,
            risk: if approval_id.is_some() {
                "high_impact".to_owned()
            } else {
                "read_only".to_owned()
            },
            authorization_code: call_is_terminal.then(|| "allowed".to_owned()),
            authorization_policy_version: call_is_terminal.then(|| "policy-v1".to_owned()),
            authorization_state_digest: call_is_terminal.then(|| "auth-state".to_owned()),
            disclosure_schema_fingerprint: call_is_terminal
                .then(|| "disclosure-fingerprint".to_owned()),
            result_classification: call_is_terminal.then(|| "internal".to_owned()),
            result_egress_decision_id: None,
            result_egress_manifest_hash: None,
            application_audit_ref: None,
            approval_id,
            idempotency_key: Some(call_id.to_string()),
            correlation_id: Some("tool-correlation".to_owned()),
            causation_id: Some("tool-causation".to_owned()),
            delegation_reference: None,
            lease_generation: 0,
            state: call_state.to_owned(),
            completed_at: call_is_terminal
                .then_some(now().unix_timestamp() - completed_seconds_ago),
        },
    )
    .await
    .expect("tool call should seed");
    if let (Some(approval_id), Some(approval_state)) = (approval_id, approval_state) {
        let decided = approval_state != "pending";
        let consumed = approval_state == "consumed";
        AiApprovalRecord::insert(
            database,
            CreateAiApprovalRecordInput {
                id: approval_id,
                tool_call_id: call_id,
                session_id,
                principal_subject: "retention-user".to_owned(),
                principal_reference_fingerprint: "principal-fingerprint".to_owned(),
                delegated_actor_subject: None,
                delegation_reference: None,
                argument_hash: "argument-hash".to_owned(),
                tool_fingerprint: "tool-fingerprint".to_owned(),
                binding_hash: "binding-hash".to_owned(),
                execution_target_id: "local".to_owned(),
                target_schema_fingerprint: "schema-fingerprint".to_owned(),
                operation_name: "RetentionTest".to_owned(),
                operation_document_hash: "document-hash".to_owned(),
                result_projection_fingerprint: "projection-fingerprint".to_owned(),
                disclosure_schema_fingerprint: "disclosure-fingerprint".to_owned(),
                policy_version: "policy-v1".to_owned(),
                authorization_state_digest: "auth-state".to_owned(),
                protected_resource_bindings: Some(serde_json::json!({"protected": "resources"})),
                protected_action_preview: Some(serde_json::json!({"protected": "preview"})),
                payload_purged_at: None,
                action_preview_hash: "preview-hash".to_owned(),
                state: approval_state.to_owned(),
                recent_mfa_required: true,
                approver_subject: decided.then(|| "retention-reviewer".to_owned()),
                expires_at: now().unix_timestamp() + 3_600,
                decided_at: decided.then_some(now().unix_timestamp() - 95),
                maximum_uses: 1,
                consumed_uses: i64::from(consumed),
                consumed_at: consumed.then_some(now().unix_timestamp() - completed_seconds_ago),
            },
        )
        .await
        .expect("tool approval should seed");
    }
    (call_id, approval_id)
}

pub(super) async fn seed_events(database: &Database<SqliteBackend>, session_id: Uuid) {
    for (sequence, event_type) in [
        (1, "provider_live_delta"),
        (2, "message_queued"),
        (3, "run_completed"),
    ] {
        AiSessionEventRecord::insert(
            database,
            CreateAiSessionEventRecordInput {
                id: Uuid::new_v4(),
                session_id,
                sequence,
                event_type: event_type.to_owned(),
                run_id: None,
                causation_id: None,
                correlation_id: format!("event-{sequence}"),
                protected_payload: serde_json::json!({"protected": true}),
            },
        )
        .await
        .expect("session event should seed");
    }
}

pub(super) async fn seed_run_checkpoints(
    database: &Database<SqliteBackend>,
    run_id: Uuid,
    count: usize,
) -> Vec<Uuid> {
    let checkpoint_ids = (0..count).map(|_| Uuid::new_v4()).collect();
    seed_run_checkpoints_with_ids(database, run_id, checkpoint_ids).await
}

pub(super) async fn seed_run_checkpoints_with_ids(
    database: &Database<SqliteBackend>,
    run_id: Uuid,
    ids: Vec<Uuid>,
) -> Vec<Uuid> {
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let attempt_id = Uuid::new_v4();
                // Only a claimed run has checkpoints.
                let lease_generation = run.lease_generation.max(1);
                let mut checkpoint_ids = Vec::with_capacity(ids.len());
                for (index, checkpoint_id) in ids.into_iter().enumerate() {
                    tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                        id: checkpoint_id,
                        run_id,
                        attempt_id,
                        lease_generation,
                        checkpoint_kind: format!("retention_test_{index}"),
                        provider_response_id: None,
                        budget_reservation_id: None,
                        assistant_message_id: None,
                        protected_state: Some(serde_json::json!({
                            "protected": index,
                        })),
                        checkpoint_hash: format!("retention-checkpoint-hash-{index}"),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    checkpoint_ids.push(checkpoint_id);
                }
                if let Some(latest_checkpoint_id) = checkpoint_ids.last().copied() {
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &run.id,
                            run.row_version,
                            AiRunRecordWhereInput::default(),
                            UpdateAiRunRecordInput {
                                lease_generation: Some(lease_generation),
                                latest_checkpoint_id: Some(Some(latest_checkpoint_id)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                }
                Ok(checkpoint_ids)
            })
        })
        .await
        .expect("run checkpoints should seed")
}

pub(super) async fn seed_protected_checkpoint_history(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    make_current: bool,
    with_outcome: bool,
) -> AiRunCheckpointRecord {
    seed_protected_checkpoint_history_with_id(
        database,
        session_id,
        run_id,
        Uuid::new_v4(),
        make_current,
        with_outcome,
    )
    .await
}

pub(super) async fn seed_protected_checkpoint_history_with_id(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    checkpoint_id: Uuid,
    make_current: bool,
    with_outcome: bool,
) -> AiRunCheckpointRecord {
    let wall_clock = OffsetDateTime::now_utc().unix_timestamp();
    let worker_id = format!("checkpoint-retention-{run_id}");
    let attempt = AiRunAttemptRecord::insert(
        database,
        CreateAiRunAttemptRecordInput {
            run_id,
            lease_generation: 1,
            worker_id: worker_id.clone(),
            claimed_at: wall_clock - 10,
            finished_at: None,
            provider_response_id: None,
            outcome_code: None,
        },
    )
    .await
    .expect("checkpoint attempt should seed");
    let attempt_id = attempt.id;
    let provider_response_id = format!("checkpoint-response-{run_id}");
    let budget = AiBudgetReservationRecord::insert(
        database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: "tenant".to_owned(),
            scope_id: "retention".to_owned(),
            tenant_id: Some("retention".to_owned()),
            principal_kind: "user".to_owned(),
            principal_subject: "retention-user".to_owned(),
            session_id,
            run_id,
            attempt_id,
            lease_generation: 1,
            provider_kind: "mock".to_owned(),
            provider_model: "retention-test".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "retention-pricing-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: Some(1),
            actual_cached_input_tokens: Some(0),
            actual_output_tokens: Some(1),
            actual_tool_units: Some(0),
            actual_image_units: Some(0),
            actual_cost_microunits: Some(1),
            actual_runs: Some(1),
            idempotency_key: format!("checkpoint-retention-{run_id}"),
            state: "committed".to_owned(),
            expires_at: wall_clock + 3_600,
            reconciled_at: Some(wall_clock),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("checkpoint budget should seed");
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let updated = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            attempt_id: Some(Some(attempt_id)),
                            lease_generation: Some(1),
                            latest_checkpoint_id: make_current.then_some(Some(checkpoint_id)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                    id: checkpoint_id,
                    run_id,
                    attempt_id,
                    lease_generation: 1,
                    checkpoint_kind: "provider_turn_persisted".to_owned(),
                    provider_response_id: Some(provider_response_id),
                    budget_reservation_id: Some(budget.id),
                    assistant_message_id: None,
                    protected_state: Some(serde_json::json!({"protected": "provider"})),
                    checkpoint_hash: "a".repeat(64),
                })
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("protected checkpoint should seed");
    let checkpoint = AiRunCheckpointRecord::find_by_id(database, &checkpoint_id)
        .await
        .expect("protected checkpoint lookup should succeed")
        .expect("protected checkpoint should exist");
    if with_outcome {
        AiRunAttemptOutcomeRecord::insert(
            database,
            CreateAiRunAttemptOutcomeRecordInput {
                attempt_id,
                run_id,
                lease_generation: 1,
                worker_id,
                final_state: "completed".to_owned(),
                outcome_code: "retention_test_completed".to_owned(),
                provider_response_id: checkpoint.provider_response_id.clone(),
                finished_at: checkpoint.created_at + 60,
            },
        )
        .await
        .expect("checkpoint attempt outcome should seed");
    }
    checkpoint
}

pub(super) async fn seed_final_output_checkpoint(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    run_id: Uuid,
    provider_checkpoint: &AiRunCheckpointRecord,
) -> Uuid {
    let provider_checkpoint = provider_checkpoint.clone();
    let message_id = Uuid::new_v4();
    let checkpoint_hash = crate::orm_runs::final_output_checkpoint_hash(
        crate::AiRunId(run_id),
        provider_checkpoint.attempt_id,
        provider_checkpoint.lease_generation,
        message_id,
        provider_checkpoint.provider_response_id.as_deref(),
        provider_checkpoint
            .budget_reservation_id
            .expect("test provider checkpoint should bind a budget"),
    );
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let session = tx
                    .find_by_id::<AiSessionRecord>(&session_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let run = tx
                    .find_by_id::<AiRunRecord>(&run_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let session_update = tx
                    .compare_and_swap::<AiSessionRecord>(
                        &session.id,
                        session.row_version,
                        AiSessionRecordWhereInput::default(),
                        UpdateAiSessionRecordInput {
                            message_head: Some(2),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                let run_update = tx
                    .compare_and_swap::<AiRunRecord>(
                        &run.id,
                        run.row_version,
                        AiRunRecordWhereInput::default(),
                        UpdateAiRunRecordInput {
                            latest_checkpoint_id: Some(Some(message_id)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(session_update, ConditionalUpdateOutcome::Updated(_))
                    || !matches!(run_update, ConditionalUpdateOutcome::Updated(_))
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
                    id: message_id,
                    session_id,
                    sequence: 2,
                    message_role: "assistant".to_owned(),
                    author_principal_kind: None,
                    author_subject: None,
                    client_message_id: None,
                    content_hash: None,
                    run_id: Some(run_id),
                    provider_kind: Some("mock".to_owned()),
                    provider_model: Some("retention-test".to_owned()),
                    protected_preview: Some(serde_json::json!({"protected": "assistant"})),
                    block_count: 1,
                    completion_state: "complete".to_owned(),
                    finalized_at: Some(provider_checkpoint.created_at),
                    content_purged_at: None,
                })
                .await
                .map_err(OrmPublicError::from)?;
                tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
                    id: Uuid::new_v4(),
                    message_id,
                    block_index: 0,
                    block_kind: "text".to_owned(),
                    protected_content: serde_json::json!({"protected": "assistant-block"}),
                    byte_count: 9,
                    line_count: 1,
                })
                .await
                .map_err(OrmPublicError::from)?;
                tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                    id: message_id,
                    run_id,
                    attempt_id: provider_checkpoint.attempt_id,
                    lease_generation: provider_checkpoint.lease_generation,
                    checkpoint_kind: "assistant_output_persisted".to_owned(),
                    provider_response_id: provider_checkpoint.provider_response_id,
                    budget_reservation_id: provider_checkpoint.budget_reservation_id,
                    assistant_message_id: Some(message_id),
                    protected_state: None,
                    checkpoint_hash,
                })
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .expect("final-output checkpoint should seed");
    message_id
}

pub(super) async fn bind_tool_call_to_checkpoint(
    database: &Database<SqliteBackend>,
    call_id: Uuid,
    checkpoint: &AiRunCheckpointRecord,
) {
    let checkpoint = checkpoint.clone();
    database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let call = tx
                    .find_by_id::<AiToolCallRecord>(&call_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let step = tx
                    .find_by_id::<AiRunStepRecord>(&call_id)
                    .await
                    .map_err(OrmPublicError::from)?
                    .ok_or_else(OrmPublicError::not_found)?;
                let call_update = tx
                    .compare_and_swap::<AiToolCallRecord>(
                        &call.id,
                        call.row_version,
                        AiToolCallRecordWhereInput::default(),
                        UpdateAiToolCallRecordInput {
                            provider_response_id: Some(checkpoint.provider_response_id.clone()),
                            budget_reservation_id: Some(checkpoint.budget_reservation_id),
                            lease_generation: Some(checkpoint.lease_generation),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                let step_update = tx
                    .compare_and_swap::<AiRunStepRecord>(
                        &step.id,
                        step.row_version,
                        AiRunStepRecordWhereInput::default(),
                        UpdateAiRunStepRecordInput {
                            lease_generation: Some(checkpoint.lease_generation),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(call_update, ConditionalUpdateOutcome::Updated(_))
                    || !matches!(step_update, ConditionalUpdateOutcome::Updated(_))
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
        .expect("checkpoint tool dependency should bind");
}

// The seeded session has a single message, so position 1 is its only valid
// checkpoint position, and a session holds one checkpoint per position.
pub(super) async fn seed_context_checkpoints(database: &Database<SqliteBackend>, session_id: Uuid) {
    seed_context_checkpoint_positions(database, session_id, &[1]).await;
}

pub(super) async fn seed_context_checkpoint_positions(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    positions: &[i64],
) {
    for through_sequence in positions {
        AiContextCheckpointRecord::insert(
            database,
            CreateAiContextCheckpointRecordInput {
                id: Uuid::new_v4(),
                session_id,
                through_sequence: *through_sequence,
                source_hash: format!("context-source-{through_sequence}"),
                token_estimate: 10,
                provider_kind: "mock".to_owned(),
                provider_model: "retention-test".to_owned(),
                protected_summary: serde_json::json!({"protected": true}),
                invalidated_at: None,
            },
        )
        .await
        .expect("context checkpoint should seed");
    }
}

pub(super) async fn seed_inbox_event(
    database: &Database<SqliteBackend>,
    scope: &AiScope,
    session_id: Uuid,
) {
    AiInboxEventRecord::insert(
        database,
        CreateAiInboxEventRecordInput {
            id: Uuid::new_v4(),
            principal_kind: "user".to_owned(),
            principal_subject: "retention-user".to_owned(),
            scope_key: crate::ai_scope_key(scope),
            scope_kind: scope.kind.clone(),
            scope_id: scope.id.clone(),
            tenant_id: scope.tenant_id.clone(),
            sequence: 1,
            session_id: Some(session_id),
            event_type: "session_deleting".to_owned(),
            protected_payload: Some(serde_json::json!({"protected": "inbox content"})),
            payload_purged_at: None,
        },
    )
    .await
    .expect("inbox event should seed");
}
