use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver};
use graphql_orm::graphql::errors::OrmPublicError;

use super::storage::{StoredCheckpointPayload, StoredParent};
use super::types::{
    AiContextCompactionLimits, AiLoadedContextCheckpoint, AiPersistedContextCheckpoint,
    AiPreparedContextCompaction,
};
use super::validation::{
    summary_text, validate_checkpoint_record, validate_result, validate_session_binding,
};
use crate::orm_runs::PreparedContextCheckpoint;
use crate::orm_support::{content_context, map_context_compaction as map_orm, record_scope};
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiProviderCallResult, AiRunLease, AiScope, AiSessionAction,
    OrmAiRunService,
};

/// ORM-backed context compaction and latest-checkpoint service.
///
/// Preparation and loading rehydrate the current principal and renew the run
/// fence. Persistence accepts only a result produced from the exact prepared
/// request with a committed budget observation and exact source manifest, then
/// rechecks every source row and block atomically before inserting the
/// protected summary.
pub struct OrmAiContextCompactionService {
    pub(super) run_service: OrmAiRunService,
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiContextCompactionLimits,
}

impl OrmAiContextCompactionService {
    /// Creates a protected context-compaction service.
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
        limits: AiContextCompactionLimits,
    ) -> Self {
        Self {
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            protection_policy,
            content_protector,
            clock,
            limits,
        }
    }

    /// Persists a provider result produced from one exact prepared compaction.
    ///
    /// # Errors
    ///
    /// Fails closed unless the result matches the current run fence, exact
    /// request, provider/model, and exact source manifest; has committed,
    /// positive usage; contains only bounded visible summary text; and every
    /// parent/message/block still exactly matches inside the final fenced
    /// transaction.
    pub async fn persist(
        &self,
        prepared: AiPreparedContextCompaction,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedContextCheckpoint, AiError> {
        validate_result(&prepared, result)?;
        let summary = summary_text(result.events(), prepared.limits.maximum_summary_bytes)?;
        let token_estimate =
            i64::try_from(result.usage().output_tokens).map_err(|_| AiError::Conflict)?;
        if token_estimate <= 0 {
            return Err(AiError::Conflict);
        }
        let (_principal, policy) = self.authorize(&prepared.lease, &prepared.scope).await?;
        let payload = StoredCheckpointPayload {
            format_version: 1,
            checkpoint_id: prepared.checkpoint_id,
            session_id: prepared.lease.session_id().0,
            through_sequence: prepared.through_sequence,
            source_hash: prepared.source_hash.clone(),
            summary,
            parent: prepared.parent.as_ref().map(|parent| StoredParent {
                checkpoint_id: parent.id,
                through_sequence: parent.through_sequence,
                source_hash: parent.source_hash.clone(),
            }),
            source_messages: prepared.provenance.clone(),
            run_id: prepared.lease.run_id().0,
            attempt_id: prepared.lease.attempt_id(),
            lease_generation: prepared.lease.lease_generation(),
            budget_reservation_id: result.budget_reservation_id().0,
        };
        let protected_summary = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_context_checkpoints",
                    prepared.checkpoint_id,
                    "protected_summary",
                    &prepared.scope,
                ),
                serde_json::to_value(payload).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let checkpoint_id = prepared.checkpoint_id;
        let through_sequence = prepared.through_sequence;
        let source_hash = prepared.source_hash.clone();
        let lease = self
            .run_service
            .append_context_checkpoint(
                &prepared.lease,
                PreparedContextCheckpoint {
                    id: checkpoint_id,
                    through_sequence,
                    source_hash: source_hash.clone(),
                    token_estimate,
                    selection: prepared.selection,
                    protected_summary,
                    expected_parent: prepared.parent,
                    sources: prepared.sources,
                    maximum_checkpoints_per_session: prepared
                        .limits
                        .maximum_checkpoints_per_session,
                    expected_owner_principal_kind: prepared.expected_owner_principal_kind,
                    expected_owner_subject: prepared.expected_owner_subject,
                    expected_scope_kind: prepared.scope.kind,
                    expected_scope_id: prepared.scope.id,
                    expected_tenant_id: prepared.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedContextCheckpoint {
            checkpoint_id,
            through_sequence,
            source_hash,
            token_estimate,
            lease,
        })
    }

    /// Loads and opens the latest valid protected checkpoint for one current
    /// run, returning a renewed fence.
    ///
    /// # Errors
    ///
    /// Fails closed for stale authority/fencing, malformed or over-bound
    /// checkpoint state, unready protection, or protected-content failure.
    pub async fn load_latest(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiLoadedContextCheckpoint>, AiError> {
        let lease = self.run_service.heartbeat(lease).await?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = record_scope(&session);
        validate_session_binding(&session, &lease, &scope)?;
        let (_principal, policy) = self.authorize(&lease, &scope).await?;
        let checkpoints = self.checkpoints(session.id).await?;
        if checkpoints.len() > self.limits.maximum_checkpoints_per_session {
            return Err(AiError::Conflict);
        }
        for checkpoint in &checkpoints {
            validate_checkpoint_record(checkpoint, session.id, session.message_head)?;
        }
        let Some(checkpoint) = checkpoints
            .iter()
            .find(|checkpoint| checkpoint.invalidated_at.is_none())
        else {
            return Ok(None);
        };
        let opened = self
            .open_checkpoint_chain(&policy, &scope, &checkpoints, checkpoint)
            .await?;
        Ok(Some(AiLoadedContextCheckpoint {
            checkpoint_id: checkpoint.id,
            through_sequence: checkpoint.through_sequence,
            source_hash: checkpoint.source_hash.clone(),
            token_estimate: checkpoint.token_estimate,
            provider_kind: checkpoint.provider_kind.clone(),
            provider_model: checkpoint.provider_model.clone(),
            summary: opened.summary,
            parent_checkpoint_id: opened.parent.map(|parent| parent.checkpoint_id),
            source_messages: opened.source_messages,
            lease,
        }))
    }

    pub(super) async fn authorize(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(agql_auth::ResolvedPrincipal, AiContentProtectionPolicy), AiError> {
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            lease.principal_reference(),
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .access_policy
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_session(
                    principal.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let policy = self
            .protection_policy
            .resolve(principal.principal(), scope)
            .await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok((principal, policy))
    }
}
