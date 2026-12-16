use graphql_orm::graphql::orm::{ApplyOptions, OrmSchemaModule};
use graphql_orm::prelude::{Database, SqliteBackend};
use uuid::Uuid;

use crate::persistence::{
    AiApprovalRecord, AiAttachmentArtifactRecord, AiAttachmentRecord, AiAuditEventRecord,
    AiBudgetPolicyRecord, AiEgressConsentRecord, AiMessageRecord, AiPricingPolicyRecord,
    AiRunRecord, AiSessionRecord,
};
use crate::{
    AiAttachmentServiceLimits, AiBudgetAmounts, AiBudgetPolicyManagementLimits,
    AiPricingCatalogManagementLimits, AiScope,
};

use super::super::{AiRestoreAttachmentMetadataAuditLimits, AiRestorePolicyAuditLimits};

pub(super) async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-restore-collector-test-v1",
            "AI restore collector test",
            module.entities(),
        )
        .await
        .expect("AI schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    database
}

pub(super) async fn seed_run(
    database: &Database<SqliteBackend>,
    state: &str,
    lease_started_at: i64,
) -> Uuid {
    let id = Uuid::new_v4();
    AiRunRecord::insert(
        database,
        crate::persistence::CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id,
            session_id: Uuid::new_v4(),
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::json!({"subject": "restore-test"}),
            state: state.to_owned(),
            attempt_id: Some(Uuid::new_v4()),
            lease_owner: Some("restored-worker".to_owned()),
            lease_generation: 2,
            lease_expires_at: Some(lease_started_at + 60),
            lease_heartbeat_at: Some(lease_started_at),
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
    .expect("run should insert");
    id
}

pub(super) async fn seed_approval(database: &Database<SqliteBackend>) {
    AiApprovalRecord::insert(
        database,
        crate::persistence::CreateAiApprovalRecordInput {
            id: Uuid::new_v4(),
            tool_call_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            principal_subject: "restore-test".to_owned(),
            principal_reference_fingerprint: "principal-fingerprint".to_owned(),
            delegated_actor_subject: None,
            delegation_reference: None,
            argument_hash: "argument-hash".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            binding_hash: "binding-hash".to_owned(),
            execution_target_id: "local-application".to_owned(),
            target_schema_fingerprint: "schema-fingerprint".to_owned(),
            operation_name: "RestoreTest".to_owned(),
            operation_document_hash: "operation-hash".to_owned(),
            result_projection_fingerprint: "projection-fingerprint".to_owned(),
            disclosure_schema_fingerprint: "disclosure-fingerprint".to_owned(),
            policy_version: "policy-v1".to_owned(),
            authorization_state_digest: "authorization-digest".to_owned(),
            protected_resource_bindings: None,
            protected_action_preview: None,
            payload_purged_at: Some(1),
            action_preview_hash: "preview-hash".to_owned(),
            state: "approved".to_owned(),
            recent_mfa_required: false,
            approver_subject: Some("approver".to_owned()),
            expires_at: 2_000_000_000,
            decided_at: Some(1_900_000_000),
            maximum_uses: 1,
            consumed_uses: 0,
            consumed_at: None,
        },
    )
    .await
    .expect("approval should insert");
}

pub(super) async fn seed_consent(database: &Database<SqliteBackend>) {
    AiEgressConsentRecord::insert(
        database,
        crate::persistence::CreateAiEgressConsentRecordInput {
            principal_subject: "restore-test".to_owned(),
            scope_kind: "project".to_owned(),
            scope_id: "project-1".to_owned(),
            tenant_id: Some("tenant-1".to_owned()),
            destination: "managed-provider".to_owned(),
            capability: "model-inference".to_owned(),
            purpose: "restore-test".to_owned(),
            purpose_grant_reference: "grant-1".to_owned(),
            manifest_constraints_hash: "manifest-hash".to_owned(),
            assurance: "standard".to_owned(),
            granted_at: 1_900_000_000,
            expires_at: 2_000_000_000,
            revoked_at: None,
        },
    )
    .await
    .expect("egress consent should insert");
}

pub(super) fn policy_audit_limits(
    maximum_budget_policies: usize,
    maximum_pricing_policies: usize,
    maximum_audit_events: usize,
) -> AiRestorePolicyAuditLimits {
    let budget = AiBudgetPolicyManagementLimits::new(
        AiBudgetAmounts {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            tool_units: 1_000_000,
            image_units: 1_000_000,
            cost_microunits: 1_000_000,
            runs: 1_000_000,
        },
        10,
    )
    .expect("test budget limits should validate");
    let pricing = AiPricingCatalogManagementLimits::new(1_000_000, 1_000_000, 10)
        .expect("test pricing limits should validate")
        .with_maximum_builtin_tool_microunits_per_call(1_000_000);
    AiRestorePolicyAuditLimits::new(
        budget,
        pricing,
        maximum_budget_policies,
        maximum_pricing_policies,
        maximum_audit_events,
    )
    .expect("test policy-audit limits should validate")
}

pub(super) async fn seed_budget_policy(
    database: &Database<SqliteBackend>,
    scope_key_override: Option<&str>,
    maximum_input_tokens: i64,
) {
    let scope = AiScope::new("project", "restore-project").with_tenant_id("tenant-1");
    AiBudgetPolicyRecord::insert(
        database,
        crate::persistence::CreateAiBudgetPolicyRecordInput {
            id: uuid::Uuid::new_v4(),
            provisioned_by: None,
            scope_key: scope_key_override
                .map(str::to_owned)
                .unwrap_or_else(|| crate::ai_scope_key(&scope)),
            scope_kind: scope.kind,
            scope_id: scope.id,
            tenant_id: scope.tenant_id,
            principal_kind: Some("user".to_owned()),
            principal_subject: Some("restore-user".to_owned()),
            interval_kind: "day".to_owned(),
            maximum_input_tokens: Some(maximum_input_tokens),
            maximum_output_tokens: Some(10_000),
            maximum_tool_units: None,
            maximum_image_units: None,
            maximum_cost_microunits: Some(100_000),
            maximum_runs: Some(100),
            enabled: true,
        },
    )
    .await
    .expect("budget policy should insert");
}

pub(super) async fn seed_pricing_policy(
    database: &Database<SqliteBackend>,
    fixed_call_microunits: i64,
    creator_kind: &str,
    with_audit: bool,
) -> String {
    let id = Uuid::new_v4();
    let version_reference = format!("pricing:{id}");
    let scope = AiScope::new("project", "restore-project").with_tenant_id("tenant-1");
    AiPricingPolicyRecord::insert(
        database,
        crate::persistence::CreateAiPricingPolicyRecordInput {
            id,
            version_reference: version_reference.clone(),
            scope_key: crate::ai_scope_key(&scope),
            scope_kind: scope.kind,
            scope_id: scope.id,
            tenant_id: scope.tenant_id,
            provider_kind: "openai".to_owned(),
            provider_model: "gpt-restore".to_owned(),
            fixed_call_microunits,
            input_microunits_per_million: 100_000,
            cached_input_microunits_per_million: 50_000,
            output_microunits_per_million: 200_000,
            web_search_microunits_per_call: 10_000,
            file_search_microunits_per_call: 20_000,
            created_by_principal_kind: creator_kind.to_owned(),
            created_by_subject: "restore-admin".to_owned(),
        },
    )
    .await
    .expect("pricing policy should insert");
    if with_audit {
        seed_pricing_audit(database, &version_reference, creator_kind).await;
    }
    version_reference
}

pub(super) async fn seed_pricing_audit(
    database: &Database<SqliteBackend>,
    version_reference: &str,
    creator_kind: &str,
) {
    AiAuditEventRecord::insert(
        database,
        crate::persistence::CreateAiAuditEventRecordInput {
            actor_principal_kind: creator_kind.to_owned(),
            actor_subject: "restore-admin".to_owned(),
            action: "ai.pricing_policy.create".to_owned(),
            resource_kind: "pricing_policy".to_owned(),
            resource_reference: version_reference.to_owned(),
            outcome: "allowed".to_owned(),
            reason_code: "immutable_pricing_version_created".to_owned(),
            correlation_id: Uuid::new_v4().to_string(),
            causation_id: None,
            policy_version: None,
        },
    )
    .await
    .expect("pricing creation audit should insert");
}

pub(super) fn attachment_metadata_audit_limits(
    maximum_attachments: usize,
    maximum_artifacts: usize,
) -> AiRestoreAttachmentMetadataAuditLimits {
    AiRestoreAttachmentMetadataAuditLimits::new(
        AiAttachmentServiceLimits::default(),
        maximum_attachments,
        maximum_artifacts,
    )
    .expect("test attachment metadata-audit limits should validate")
}

pub(super) async fn seed_attachment_session(database: &Database<SqliteBackend>) -> (Uuid, Uuid) {
    let session_id = Uuid::new_v4();
    let message_id = Uuid::new_v4();
    AiSessionRecord::insert(
        database,
        crate::persistence::CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "restore-attachment-user".to_owned(),
            tenant_id: Some("tenant-1".to_owned()),
            scope_kind: "project".to_owned(),
            scope_id: "restore-attachments".to_owned(),
            title: "Restore attachment test".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 1,
            last_activity_at: 1_900_000_000,
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("attachment parent session should insert");
    AiMessageRecord::insert(
        database,
        crate::persistence::CreateAiMessageRecordInput {
            id: message_id,
            session_id,
            sequence: 1,
            message_role: "user".to_owned(),
            author_principal_kind: Some("user".to_owned()),
            author_subject: Some("restore-attachment-user".to_owned()),
            client_message_id: Some(Uuid::new_v4()),
            content_hash: Some("restore-attachment-content".to_owned()),
            run_id: None,
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 0,
            completion_state: "complete".to_owned(),
            finalized_at: Some(1_900_000_000),
            content_purged_at: None,
        },
    )
    .await
    .expect("attachment parent message should insert");
    (session_id, message_id)
}

pub(super) async fn seed_released_attachment(
    database: &Database<SqliteBackend>,
    session_id: Uuid,
    message_id: Option<Uuid>,
    blob_reference: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    AiAttachmentRecord::insert(
        database,
        crate::persistence::CreateAiAttachmentRecordInput {
            id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "restore-attachment-user".to_owned(),
            session_id,
            message_id,
            blob_reference: Some(blob_reference.to_owned()),
            quarantine_blob_reference: None,
            safe_filename: "restored.txt".to_owned(),
            declared_mime: Some("text/plain".to_owned()),
            detected_mime: Some("text/plain".to_owned()),
            expected_byte_count: Some(7),
            byte_count: Some(7),
            sha256: Some("0".repeat(64)),
            upload_token_hash: None,
            upload_expires_at: Some(2_000_000_000),
            quarantine_state: "released".to_owned(),
            scan_state: "clean".to_owned(),
            processing_state: "complete".to_owned(),
            processing_expires_at: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            scanner_version: Some("restore-scanner-v1".to_owned()),
            acceptance_policy_version: Some("restore-policy-v1".to_owned()),
            rejection_code: None,
            finalized_at: Some(1_900_000_000),
            deleted_at: None,
        },
    )
    .await
    .expect("released attachment should insert");
    id
}

pub(super) async fn seed_active_artifact(
    database: &Database<SqliteBackend>,
    attachment_id: Uuid,
    blob_reference: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    AiAttachmentArtifactRecord::insert(
        database,
        crate::persistence::CreateAiAttachmentArtifactRecordInput {
            id,
            attachment_id,
            artifact_kind: "extracted_text".to_owned(),
            blob_reference: Some(blob_reference.to_owned()),
            protected_content: None,
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 7,
            sha256: Some("1".repeat(64)),
            provider_kind: None,
            provider_profile_id: None,
            provider_reference: None,
            provider_expires_at: None,
            provider_delete_requested_at: None,
            provider_delete_attempts: None,
            cleanup_state: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            deleted_at: None,
        },
    )
    .await
    .expect("active attachment artifact should insert");
    id
}
