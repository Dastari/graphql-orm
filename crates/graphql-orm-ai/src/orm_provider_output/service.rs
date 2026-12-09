//! Fenced service entrypoint and session-binding checks for completed provider output.

use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReferenceKind};
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use crate::message_preview::canonical_message_preview;
use crate::orm_runs::{
    PreparedProviderBlock, PreparedProviderOutput, final_output_checkpoint_hash,
};
use crate::orm_support::map_orm;
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiError,
    AiProviderCallResult, AiRunLease, AiScope, AiSessionAction, AiSessionId,
    ContentProtectionContext, OrmAiRunService,
};

use super::blocks::{bounded_prefix, normalize_blocks};
use super::protection::{context, protect_value};
use super::types::{AiPersistedProviderOutput, AiProviderOutputLimits};

/// Persists a successful provider result as a protected assistant message,
/// windowable blocks, and one durable session event.
pub struct OrmAiProviderOutputService {
    run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    clock: Arc<dyn Clock>,
    limits: AiProviderOutputLimits,
}

impl OrmAiProviderOutputService {
    /// Creates a fenced provider-output service.
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        clock: Arc<dyn Clock>,
        limits: AiProviderOutputLimits,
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

    /// Persists one exactly bound successful provider result.
    ///
    /// Current principal authority, owner/tenant/session state, scope access,
    /// protection readiness, and the complete run fence are rechecked. The
    /// message shell remains small while potentially large output is split into
    /// independently fetched blocks.
    ///
    /// # Errors
    ///
    /// Fails closed for a swapped result, stale principal/fence, owner/scope or
    /// policy denial, unready content protection, oversized/malformed output,
    /// CAS conflict, or persistence failure.
    pub async fn persist(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        if result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || !result.completes_interactive_tool_calls()
        {
            return Err(AiError::Conflict);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;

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
            .can_access_scope(principal.principal(), &scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_session(
                    principal.principal(),
                    AiSessionId(session.id),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        let policy = self
            .protection_policy
            .resolve(principal.principal(), &scope)
            .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }

        let message_id = Uuid::new_v4();
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let raw_blocks = normalize_blocks(result.events(), self.limits)?;
        let preview_text = raw_blocks
            .iter()
            .find_map(|block| (block.kind == "text").then_some(block.preview_text.as_str()))
            .unwrap_or("[structured assistant response]");
        let preview_text = bounded_prefix(preview_text, self.limits.maximum_preview_bytes);
        let protected_preview = self
            .protect(
                &policy,
                context(
                    "graphql_orm_ai_messages",
                    message_id,
                    "protected_preview",
                    &scope,
                ),
                canonical_message_preview(preview_text),
            )
            .await?;

        let mut blocks = Vec::with_capacity(raw_blocks.len());
        for raw in raw_blocks {
            let block_id = Uuid::new_v4();
            let protected_content = self
                .protect(
                    &policy,
                    context(
                        "graphql_orm_ai_message_blocks",
                        block_id,
                        "protected_content",
                        &scope,
                    ),
                    raw.value,
                )
                .await?;
            blocks.push(PreparedProviderBlock {
                id: block_id,
                kind: raw.kind,
                protected_content,
                byte_count: i64::try_from(raw.byte_count)
                    .map_err(|_| AiError::InvalidInput("provider output too large".to_owned()))?,
                line_count: i64::try_from(raw.line_count)
                    .map_err(|_| AiError::InvalidInput("provider output too large".to_owned()))?,
            });
        }
        let protected_event = self
            .protect(
                &policy,
                context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({
                    "messageId": message_id,
                    "runId": lease.run_id().0,
                    "blockCount": blocks.len(),
                    "budgetReservationId": result.budget_reservation_id().0,
                }),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({
                    "sessionId": lease.session_id().0,
                    "messageId": message_id,
                    "runId": lease.run_id().0,
                    "blockCount": blocks.len(),
                }),
            )
            .await?;
        let block_count = blocks.len();
        let checkpoint_hash = final_output_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            message_id,
            result.provider_response_id(),
            result.budget_reservation_id().0,
        );
        let renewed = self
            .run_service
            .append_provider_output(
                lease,
                PreparedProviderOutput {
                    message_id,
                    event_id,
                    inbox_event_id,
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    protected_preview,
                    protected_event,
                    protected_inbox_event,
                    blocks,
                    correlation_id: result.budget_reservation_id().0.to_string(),
                    provider_response_id: result.provider_response_id().map(str::to_owned),
                    retained_response_profile: result.retained_response_profile(),
                    budget_reservation_id: result.budget_reservation_id().0,
                    checkpoint_hash,
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: scope.kind,
                    expected_scope_id: scope.id,
                    expected_tenant_id: scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedProviderOutput {
            message_id,
            block_count,
            lease: renewed,
        })
    }

    async fn protect(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        protect_value(self.content_protector.as_ref(), policy, context, value).await
    }
}

fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = match &lease.principal_reference().kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}
