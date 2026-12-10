use agql_auth::AuthPrincipal;
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::service::OrmAiApprovalService;
use super::super::support::{canonical_preview, canonical_resources};
use crate::orm_runs::PreparedApprovalRequest;
use crate::orm_support::{content_context, principal_identity};
use crate::{AiApprovalBinding, AiApprovalId, AiCanonicalActionPreview, AiError, AiRunLease};

impl OrmAiApprovalService {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn prepare_approval_request(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: &AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        principal: &AuthPrincipal,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        native: bool,
    ) -> Result<PreparedApprovalRequest, AiError> {
        let protection =
            crate::orm_support::heap_future(|| self.protection_policy(principal, &binding.scope))
                .await?;
        let canonical_resources = canonical_resources(&binding.resources);
        let canonical_preview = canonical_preview(preview);
        let protected_resources = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_resource_bindings",
                    &binding.scope,
                ),
                serde_json::to_value(&canonical_resources)
                    .map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let protected_preview = self
            .protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_action_preview",
                    &binding.scope,
                ),
                serde_json::to_value(&canonical_preview).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let protected_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                serde_json::json!({
                    "approvalId": approval_id.0,
                    "toolCallId": binding.tool_call_id.0,
                    "state": "pending",
                    "previewHash": binding.preview_hash
                }),
            )
        })
        .await?;
        let (owner_kind, owner_subject) = principal_identity(principal);
        let binding_hash = binding.stable_hash();
        let parked_provider_wait = match parked {
            Some(parked) => Some(
                crate::orm_support::heap_future(|| {
                    self.prepare_parked_provider_wait(
                        lease,
                        approval_id,
                        binding.tool_call_id,
                        &binding.scope,
                        parked,
                        &protection,
                        native,
                    )
                })
                .await?,
            ),
            None => None,
        };
        Ok(PreparedApprovalRequest {
            id: approval_id.0,
            tool_call_id: binding.tool_call_id.0,
            principal_subject: principal.subject().to_owned(),
            principal_reference_fingerprint: binding.principal_reference_fingerprint,
            delegated_actor_subject: binding.delegated_actor_subject,
            delegation_reference: binding.delegation_reference,
            argument_hash: binding.argument_hash,
            tool_fingerprint: binding.tool_fingerprint,
            binding_hash,
            execution_target_id: binding.operation.target_id.as_str().to_owned(),
            target_schema_fingerprint: binding.operation.schema_fingerprint,
            operation_name: binding.operation.operation_name,
            operation_document_hash: binding.operation.document_hash,
            result_projection_fingerprint: binding.operation.result_projection_fingerprint,
            disclosure_schema_fingerprint: binding.operation.disclosure_schema_fingerprint,
            policy_version: binding.policy_version,
            authorization_state_digest: binding.authorization_state_digest,
            protected_resource_bindings: protected_resources,
            protected_action_preview: protected_preview,
            action_preview_hash: binding.preview_hash,
            recent_mfa_required,
            expires_at: expires_at.unix_timestamp(),
            event_id,
            protected_event,
            correlation_id: approval_id.0.to_string(),
            expected_owner_principal_kind: owner_kind,
            expected_owner_subject: owner_subject.to_owned(),
            expected_scope_kind: binding.scope.kind,
            expected_scope_id: binding.scope.id,
            expected_tenant_id: binding.scope.tenant_id,
            parked_provider_wait,
        })
    }
}
