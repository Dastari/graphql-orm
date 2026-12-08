//! Shared native checkpoint opening, egress, rule, approval, and callback-order helpers.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use uuid::Uuid;

use super::types::{NativeApprovalSource, NativeOutcomeKind, SOURCE_KIND};
use crate::orm_checkpoints::payloads::ProviderToolSnapshot;
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::{
    checkpoint_budget_matches, classification_value, enforce_size, principal_reference_kind,
};
use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_support::map_orm;
use crate::orm_tools::NativeApprovalPreparation;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiEgressEventRecord, AiRunCheckpointRecord,
    AiToolCallRecord,
};
use crate::{
    AiContentProtectionPolicy, AiEgressManifest, AiError, AiNativeToolControlKind, AiRunLease,
    AiScope, ContentProtectionContext,
};

impl OrmAiCoordinatorCheckpointService {
    pub(super) async fn validate_native_egress(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        manifest: &AiEgressManifest,
        decision_id: Uuid,
    ) -> Result<(), AiError> {
        let event =
            AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::EgressDenied)?;
        if event.run_id != Some(lease.run_id().0)
            || event.principal_subject != lease.principal_reference().subject
            || event.scope_kind != scope.kind
            || event.scope_id != scope.id
            || event.manifest_hash != manifest.stable_hash()
            || event.destination != manifest.destination
            || event.capability != "tool_result"
            || event.outcome != "allow"
            || event.classification != classification_value(manifest.maximum_classification())
            || u64::try_from(event.estimated_bytes).ok() != Some(manifest.estimated_bytes)
            || u64::try_from(event.estimated_tokens).ok() != Some(manifest.estimated_tokens)
        {
            return Err(AiError::EgressDenied);
        }
        Ok(())
    }

    pub(super) async fn open_native_checkpoint(
        &self,
        lease: &AiRunLease,
        id: Uuid,
        kind: &str,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
    ) -> Result<(AiRunCheckpointRecord, serde_json::Value), AiError> {
        let row = AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        if row.run_id != lease.run_id().0
            || row.checkpoint_kind != kind
            || row.assistant_message_id.is_some()
            || row.lease_generation <= 0
            || row.lease_generation > lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let budget = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &row.budget_reservation_id.ok_or(AiError::Conflict)?,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        if (kind == SOURCE_KIND
            && (budget.attempt_id != row.attempt_id
                || budget.lease_generation != row.lease_generation))
            || budget.lease_generation > row.lease_generation
            || !checkpoint_budget_matches(
                &budget,
                lease,
                budget.attempt_id,
                budget.lease_generation,
                scope,
                &principal_reference_kind(lease.principal_reference()),
                &budget.provider_kind,
                &budget.provider_model,
            )
        {
            return Err(AiError::Conflict);
        }
        let protected = row.protected_state.as_ref().ok_or(AiError::Conflict)?;
        enforce_size(protected, self.limits.maximum_state_bytes)?;
        if row.checkpoint_hash
            != coordinator_checkpoint_hash(
                lease.run_id(),
                row.attempt_id,
                row.lease_generation,
                row.id,
                kind,
                &budget.provider_kind,
                &budget.provider_model,
                row.provider_response_id.as_deref(),
                budget.id,
                protected,
            )?
        {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(policy, native_context(id, scope), protected)
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        Ok((row, opened))
    }

    pub(super) async fn reauthorize_native_rules(
        &self,
        lease: &AiRunLease,
        source: &NativeApprovalSource,
    ) -> Result<(), AiError> {
        let rules = self
            .rule_resolver
            .resolve_rules(lease, &source.scope)
            .await?;
        if rules.rules().fingerprint() != source.rule_fingerprint
            || source.rule_usage.validate(&rules).is_err()
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(())
    }
}

pub(super) fn native_context(id: Uuid, scope: &AiScope) -> ContentProtectionContext {
    ContentProtectionContext {
        entity: "graphql_orm_ai_run_checkpoints".to_owned(),
        row_id: id.to_string(),
        field: "protected_state".to_owned(),
        scope: scope.clone(),
    }
}

pub(super) fn validate_native_approval(
    lease: &AiRunLease,
    preparation: &NativeApprovalPreparation,
    call: &AiToolCallRecord,
    approval: &AiApprovalRecord,
) -> Result<(), AiError> {
    if approval.tool_call_id != call.id
        || approval.session_id != lease.session_id().0
        || call.approval_id != Some(approval.id)
        || approval.argument_hash != call.argument_hash
        || approval.tool_fingerprint != call.tool_fingerprint
        || approval.binding_hash != preparation.binding.stable_hash()
        || approval.action_preview_hash != preparation.binding.preview_hash
        || approval.policy_version != preparation.binding.policy_version
        || approval.authorization_state_digest != preparation.binding.authorization_state_digest
        || approval.maximum_uses != 1
        || approval.decided_at.is_none()
        || approval
            .approver_subject
            .as_deref()
            .is_none_or(str::is_empty)
        || approval.principal_reference_fingerprint
            != crate::AiApprovalBinding::principal_fingerprint(lease.principal_reference())
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_native_order<'a>(
    pending: usize,
    candidate: Uuid,
    requested: &[ProviderToolSnapshot],
    outcomes: impl IntoIterator<
        Item = (
            usize,
            Uuid,
            &'a str,
            NativeOutcomeKind,
            Option<AiNativeToolControlKind>,
        ),
    >,
) -> Result<(), AiError> {
    if requested.is_empty()
        || requested.len() > 256
        || pending >= requested.len()
        || candidate.is_nil()
    {
        return Err(AiError::Conflict);
    }
    let mut ids = BTreeSet::new();
    let mut callbacks = BTreeSet::new();
    let mut count = 0;
    for (position, (index, id, callback, kind, control)) in outcomes.into_iter().enumerate() {
        let Some(expected) = requested.get(position) else {
            return Err(AiError::Conflict);
        };
        if index != position
            || id.is_nil()
            || !ids.insert(id)
            || !callbacks.insert(callback)
            || callback != expected.call_id
            || (id == candidate) != (position == pending)
        {
            return Err(AiError::Conflict);
        }
        match (kind, control) {
            (NativeOutcomeKind::Application, None) if position != pending => (),
            (
                NativeOutcomeKind::FrameworkControl,
                Some(AiNativeToolControlKind::ApprovalPending),
            ) if position == pending => (),
            (
                NativeOutcomeKind::FrameworkControl,
                Some(AiNativeToolControlKind::ConsequentialCallsPaused),
            ) if position > pending => (),
            _ => return Err(AiError::Conflict),
        }
        count += 1;
    }
    if count != requested.len() {
        return Err(AiError::Conflict);
    }
    Ok(())
}
