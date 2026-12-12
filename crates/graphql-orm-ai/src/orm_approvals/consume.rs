use graphql_orm::graphql::errors::OrmPublicError;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::orm_runs::{PreparedApprovalConsumption, PreparedToolLifecycleEvent};
use crate::orm_support::{content_context, map_orm, principal_identity};
use crate::persisted_state::ToolCallState;
use crate::persistence::{AiApprovalRecord, AiToolCallRecord};
use crate::{
    AiApprovalAccessEvidence, AiApprovalAction, AiApprovalBinding, AiApprovalGrant, AiApprovalId,
    AiCanonicalActionPreview, AiError, AiRunLease, ConsumedAiApproval,
};

use super::binding::{
    canonical_preview, canonical_resources, canonical_second, parse_state, record_matches_binding,
    validate_binding_fields,
};
use super::outcomes::AiConsumedApproval;
use super::service::OrmAiApprovalService;

impl OrmAiApprovalService {
    /// Atomically consumes an approved grant and returns the run to `Running`.
    ///
    /// The caller must build the binding and canonical preview again from
    /// current server-owned policy/resource state. After this call, ordinary
    /// resolver authorization must still run freshly before any side effect.
    ///
    /// # Errors
    ///
    /// Fails closed for expired/revoked/mismatched/already-consumed approval,
    /// stale principal/fence, changed policy/resource/preview binding, denied
    /// access, unavailable protection, or persistence ambiguity.
    pub async fn consume_approval(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: &AiApprovalBinding,
        preview: &AiCanonicalActionPreview,
    ) -> Result<AiConsumedApproval, AiError> {
        binding.validate(preview)?;
        validate_binding_fields(binding)?;
        if binding.session_id != lease.session_id()
            || binding.principal_reference_fingerprint
                != AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
        let resolved =
            crate::orm_support::heap_future(|| self.resolve_current(lease.principal_reference()))
                .await?;
        crate::orm_support::heap_future(|| {
            self.require_registered_binding(lease, binding, ToolCallState::WaitingApproval.as_str())
        })
        .await?;
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Consume,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let record = AiApprovalRecord::find_by_id(&self.database, &approval_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !record_matches_binding(&record, binding, preview)
            || record.principal_subject != resolved.principal().subject()
        {
            return Err(AiError::Forbidden);
        }
        let decided_at = record.decided_at.ok_or(AiError::Forbidden)?;
        let grant = AiApprovalGrant {
            id: approval_id,
            binding_hash: record.binding_hash.clone(),
            approver_subject: record.approver_subject.clone().ok_or(AiError::Forbidden)?,
            state: parse_state(&record.state)?,
            approved_at: OffsetDateTime::from_unix_timestamp(decided_at)
                .map_err(|_| AiError::PersistenceFailed)?,
            expires_at: OffsetDateTime::from_unix_timestamp(record.expires_at)
                .map_err(|_| AiError::PersistenceFailed)?,
        };
        let authorized = grant.authorize(binding, now)?;
        let protection = crate::orm_support::heap_future(|| {
            self.protection_policy(resolved.principal(), &binding.scope)
        })
        .await?;
        let stored_preview = self
            .open_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_action_preview",
                    &binding.scope,
                ),
                record
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?;
        let stored_resources = self
            .open_value(
                &protection,
                content_context(
                    "graphql_orm_ai_approvals",
                    approval_id.0,
                    "protected_resource_bindings",
                    &binding.scope,
                ),
                record
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Forbidden)?,
            )
            .await?;
        if stored_preview
            != serde_json::to_value(canonical_preview(preview))
                .map_err(|_| AiError::PersistenceFailed)?
            || stored_resources
                != serde_json::to_value(canonical_resources(&binding.resources))
                    .map_err(|_| AiError::PersistenceFailed)?
        {
            return Err(AiError::Forbidden);
        }
        let evidence = AiApprovalAccessEvidence::from_binding(approval_id, binding, preview);
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_bound_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Consume,
                &evidence,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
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
                    "state": "consumed"
                }),
            )
        })
        .await?;
        let call = AiToolCallRecord::find_by_id(&self.database, &binding.tool_call_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .filter(|call| {
                call.run_id == lease.run_id().0
                    && call.state == ToolCallState::WaitingApproval.as_str()
            })
            .ok_or(AiError::Forbidden)?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = serde_json::json!({
            "toolCallId": binding.tool_call_id.0,
            "runId": lease.run_id().0,
            "toolId": call.tool_id,
        });
        let protected_started_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                started_payload.clone(),
            )
        })
        .await?;
        let protected_started_inbox_event = crate::orm_support::heap_future(|| {
            self.protect_value(
                &protection,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &binding.scope,
                ),
                started_payload,
            )
        })
        .await?;
        let (owner_kind, owner_subject) = principal_identity(resolved.principal());
        let prepared = PreparedApprovalConsumption {
            approval_id: approval_id.0,
            tool_call_id: binding.tool_call_id.0,
            binding_hash: binding.stable_hash(),
            expected_approval_version: record.row_version,
            event_id,
            protected_event,
            started_event: PreparedToolLifecycleEvent {
                event_id: started_event_id,
                inbox_event_id: started_inbox_event_id,
                protected_event: protected_started_event,
                protected_inbox_event: protected_started_inbox_event,
            },
            correlation_id: approval_id.0.to_string(),
            expected_owner_principal_kind: owner_kind,
            expected_owner_subject: owner_subject.to_owned(),
            expected_scope_kind: binding.scope.kind.clone(),
            expected_scope_id: binding.scope.id.clone(),
            expected_tenant_id: binding.scope.tenant_id.clone(),
        };
        let lease =
            crate::orm_support::heap_future(|| self.run_service.consume_approval(lease, prepared))
                .await?;
        Ok(AiConsumedApproval {
            approval: ConsumedAiApproval::new(authorized, now),
            lease,
        })
    }
}
