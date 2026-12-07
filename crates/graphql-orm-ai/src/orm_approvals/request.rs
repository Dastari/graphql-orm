use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;
use time::OffsetDateTime;
use uuid::Uuid;

use super::service::OrmAiApprovalService;
use super::support::{
    canonical_preview, canonical_resources, canonical_second, validate_binding_fields,
};
use super::types::{AiRequestedApproval, HIGH_IMPACT_RISK};
use crate::orm_runs::{
    PreparedApprovalProviderWait, PreparedApprovalRequest, coordinator_checkpoint_hash,
};
use crate::orm_support::{content_context, map_orm, principal_identity};
use crate::persistence::{AiBudgetReservationRecord, AiRunCheckpointRecord, AiToolCallRecord};
use crate::{
    AiApprovalAccessEvidence, AiApprovalAction, AiApprovalBinding, AiApprovalId,
    AiCanonicalActionPreview, AiContentProtectionPolicy, AiError, AiRunLease, AiScope, AiToolId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, ToolMaturity,
};

impl OrmAiApprovalService {
    /// Persists a pending approval and atomically parks the exact current run
    /// and tool call in `WaitingApproval`.
    ///
    /// The preview and binding must be rebuilt by server-owned code. Model
    /// prose is never an approval preview.
    ///
    /// # Errors
    ///
    /// Fails closed for a stale principal/fence, mismatched binding/tool call,
    /// invalid expiry, denied access, unavailable protection, or persistence
    /// ambiguity.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_with_id(
            lease,
            AiApprovalId::new(),
            binding,
            preview,
            expires_at,
            recent_mfa_required,
        )
        .await
    }

    pub(crate) async fn request_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_parked_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
    ) -> Result<AiRequestedApproval, AiError> {
        self.request_approval_inner(
            lease,
            approval_id,
            binding,
            preview,
            expires_at,
            recent_mfa_required,
            Some(parked),
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn request_prepared_native_approval_with_id(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: &crate::AiProviderSessionParkedWait,
        candidate_id: crate::AiToolCallId,
    ) -> Result<AiRequestedApproval, AiError> {
        crate::orm_support::heap_future(|| {
            self.request_approval_inner(
                lease,
                approval_id,
                binding,
                preview,
                expires_at,
                recent_mfa_required,
                Some(parked),
                Some(candidate_id),
            )
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_approval_inner(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: OffsetDateTime,
        recent_mfa_required: bool,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        native_candidate: Option<crate::AiToolCallId>,
    ) -> Result<AiRequestedApproval, AiError> {
        if approval_id.0.is_nil() {
            return Err(AiError::InvalidInput(
                "approval identity is invalid".to_owned(),
            ));
        }
        binding.validate(&preview)?;
        if binding.session_id != lease.session_id()
            || binding.principal_reference_fingerprint
                != AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        validate_binding_fields(&binding)?;
        let now = canonical_second(self.clock.now());
        let expires_at = canonical_second(expires_at);
        if expires_at <= now || expires_at - now > self.limits.maximum_approval_lifetime {
            return Err(AiError::InvalidInput(
                "approval expiry is invalid".to_owned(),
            ));
        }
        let resolved =
            crate::orm_support::heap_future(|| self.resolve_current(lease.principal_reference()))
                .await?;
        if native_candidate.is_some_and(|id| id != binding.tool_call_id)
            || (native_candidate.is_some() && parked.is_none())
        {
            return Err(AiError::Conflict);
        }
        let high_impact = crate::orm_support::heap_future(|| {
            self.require_registered_binding(
                lease,
                &binding,
                if native_candidate.is_some() {
                    "approval_prepared"
                } else {
                    "executing"
                },
            )
        })
        .await?;
        // A caller may add step-up to any approval but can never waive it for
        // a HighImpact tool call.
        let recent_mfa_required = recent_mfa_required || high_impact;
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let evidence = AiApprovalAccessEvidence::from_binding(approval_id, &binding, &preview);
        if !crate::orm_support::heap_future(|| {
            self.access_policy.can_access_bound_approval(
                resolved.principal(),
                &binding.scope,
                binding.session_id,
                AiApprovalAction::Request,
                &evidence,
            )
        })
        .await
        {
            return Err(AiError::Forbidden);
        }
        let protection = crate::orm_support::heap_future(|| {
            self.protection_policy(resolved.principal(), &binding.scope)
        })
        .await?;
        let canonical_resources = canonical_resources(&binding.resources);
        let canonical_preview = canonical_preview(&preview);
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
        let (owner_kind, owner_subject) = principal_identity(resolved.principal());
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
                        native_candidate.is_some(),
                    )
                })
                .await?,
            ),
            None => None,
        };
        let prepared = PreparedApprovalRequest {
            id: approval_id.0,
            tool_call_id: binding.tool_call_id.0,
            principal_subject: resolved.principal().subject().to_owned(),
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
        };
        let lease = if let Some(candidate_id) = native_candidate {
            crate::orm_support::heap_future(|| {
                self.run_service
                    .request_prepared_native_approval(lease, prepared, candidate_id)
            })
            .await?
        } else {
            crate::orm_support::heap_future(|| self.run_service.request_approval(lease, prepared))
                .await?
        };
        Ok(AiRequestedApproval { approval_id, lease })
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_parked_provider_wait(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: crate::AiToolCallId,
        scope: &AiScope,
        parked: &crate::AiProviderSessionParkedWait,
        protection: &AiContentProtectionPolicy,
        native: bool,
    ) -> Result<PreparedApprovalProviderWait, AiError> {
        if parked.wait() != crate::AiProviderSessionWaitIdentity::approval(approval_id)
            || parked.source_run_id != lease.run_id()
            || parked.source_attempt_id != lease.attempt_id()
            || parked.source_run_lease_generation != lease.lease_generation()
            || lease.latest_checkpoint_id() != Some(parked.source_checkpoint_id)
        {
            return Err(AiError::Conflict);
        }
        let source =
            AiRunCheckpointRecord::find_by_id(&self.database, &parked.source_checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        let reservation_id = source.budget_reservation_id.ok_or(AiError::Conflict)?;
        let reservation = AiBudgetReservationRecord::find_by_id(&self.database, &reservation_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if source.run_id != lease.run_id().0
            || source.attempt_id != lease.attempt_id()
            || source.lease_generation != lease.lease_generation()
            || source.checkpoint_kind
                != if native {
                    "native_approval_provider_turn_persisted"
                } else {
                    "provider_turn_persisted"
                }
            || source.checkpoint_hash != parked.source_checkpoint_fingerprint
            || reservation.run_id != lease.run_id().0
            || reservation.attempt_id != lease.attempt_id()
            || reservation.lease_generation != lease.lease_generation()
            || reservation.state != "committed"
        {
            return Err(AiError::Conflict);
        }
        let parked_checkpoint_id = Uuid::new_v4();
        let plaintext = serde_json::json!({
            "formatVersion": 1,
            "kind": "approval_wait_parked",
            "approvalId": approval_id.0,
            "toolCallId": tool_call_id.0,
            "sourceCheckpointId": source.id,
            "sourceCheckpointFingerprint": source.checkpoint_hash,
            "providerSessionBindingId": parked.binding_id,
            "providerSessionParkGeneration": parked.park_generation,
            "providerSessionContinuationFingerprint": parked.continuation_fingerprint,
        });
        let protected_parked_checkpoint = self
            .protect_value(
                protection,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    parked_checkpoint_id,
                    "protected_state",
                    scope,
                ),
                plaintext,
            )
            .await?;
        let parked_checkpoint_fingerprint = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            parked_checkpoint_id,
            "approval_wait_parked",
            &reservation.provider_kind,
            &reservation.provider_model,
            source.provider_response_id.as_deref(),
            reservation_id,
            &protected_parked_checkpoint,
        )?;
        Ok(PreparedApprovalProviderWait {
            source_checkpoint_id: source.id,
            source_checkpoint_fingerprint: source.checkpoint_hash,
            parked_checkpoint_id,
            parked_checkpoint_fingerprint,
            protected_parked_checkpoint,
            provider_kind: reservation.provider_kind,
            provider_model: reservation.provider_model,
            provider_response_id: source.provider_response_id,
            budget_reservation_id: reservation_id,
        })
    }

    pub(super) async fn require_registered_binding(
        &self,
        lease: &AiRunLease,
        binding: &AiApprovalBinding,
        expected_state: &str,
    ) -> Result<bool, AiError> {
        let call = AiToolCallRecord::find_by_id(&self.database, &binding.tool_call_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let tool_id = AiToolId::parse(call.tool_id.clone())?;
        let mut high_impact = call.risk == HIGH_IMPACT_RISK;
        if call.run_id != lease.run_id().0
            || call.lease_generation != lease.lease_generation()
            || call.state != expected_state
            || call.argument_hash != binding.argument_hash
            || call.tool_fingerprint != binding.tool_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        if let Some(descriptor) = self.tool_catalog.descriptor(&tool_id) {
            if descriptor.fingerprint != binding.tool_fingerprint
                || descriptor.graphql_contract.as_ref() != Some(&binding.operation)
                || descriptor.operation_kind != AiToolOperationKind::Mutation
                || descriptor.operation_domain != AiToolOperationDomain::Application
                || ((descriptor.maturity != ToolMaturity::SupervisedWrite
                    || descriptor.approval != crate::AiApprovalRule::OneShot)
                    && !crate::runtime::is_automatic_application_mutation(descriptor))
                || matches!(
                    descriptor.risk,
                    AiToolRisk::ReadOnly | AiToolRisk::Proposal | AiToolRisk::Secret
                )
            {
                return Err(AiError::Forbidden);
            }
            // The registered descriptor is authoritative even if the stored
            // call row recorded a lower risk.
            high_impact |= descriptor.risk == AiToolRisk::HighImpact;
            return Ok(high_impact);
        }
        let capability = self
            .tool_catalog
            .mutation_capability(&tool_id)
            .ok_or(AiError::Forbidden)?;
        let semantic = binding
            .operation
            .semantic_operation()
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != binding.tool_fingerprint
            || capability.execution_policy() != AiMutationExecutionPolicy::ApprovalRequired
            || capability.target_id() != &binding.operation.target_id
            || capability.finished_schema_fingerprint() != binding.operation.schema_fingerprint
            || capability.semantic_catalog_fingerprint() != semantic.catalog_fingerprint()
            || capability.semantic_operation_fingerprint() != semantic.operation_fingerprint()
            || capability.field_name() != semantic.field_name()
            || semantic.kind().graphql_orm_kind()
                != graphql_orm::graphql::orm::GraphqlOperationKind::Mutation
        {
            return Err(AiError::Forbidden);
        }
        Ok(high_impact)
    }
}
