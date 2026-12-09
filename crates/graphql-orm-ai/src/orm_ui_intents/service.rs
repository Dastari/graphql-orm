use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;

use super::envelope::extract_envelope;
use super::limits::AiUiIntentDeliveryLimits;
use super::support::{derived_uuid, source_hash, validate_session_binding};
use crate::orm_runs::PreparedUiIntentEvent;
use crate::orm_support::{content_context, map_orm};
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiPersistedUiIntent, AiProviderCallResult, AiRunLease, AiScope,
    AiSessionAction, AiUiIntentCatalog, AiUiIntentDeliveryService, AiUiIntentDraft,
    AiUiIntentTypeBinding, AiUiIntentTypeId, ContentProtectionContext, OrmAiRunService,
};

/// ORM-backed fenced delivery of provider-produced UI-intent suggestions.
///
/// The service accepts only one strict JSON envelope assembled from exact
/// visible text deltas of a completed, tool-free provider result. It validates
/// the exact registered type/fingerprint/schema, rehydrates current authority
/// before and after protection, requires committed matching provider usage,
/// and atomically appends protected session/inbox events plus redacted audit.
/// It never constructs or executes a route.
pub struct OrmAiUiIntentDeliveryService {
    run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    catalog: Arc<AiUiIntentCatalog>,
    clock: Arc<dyn Clock>,
    limits: AiUiIntentDeliveryLimits,
}

impl OrmAiUiIntentDeliveryService {
    /// Creates a fail-closed UI-intent event service.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        catalog: Arc<AiUiIntentCatalog>,
        clock: Arc<dyn Clock>,
        limits: AiUiIntentDeliveryLimits,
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
            catalog,
            clock,
            limits,
        }
    }

    async fn current_policy(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(ResolvedPrincipal, AiContentProtectionPolicy), AiError> {
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            lease.principal_reference(),
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if principal.reference() != lease.principal_reference()
            || principal.resolved_at() > now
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

    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}

#[async_trait]
impl AiUiIntentDeliveryService for OrmAiUiIntentDeliveryService {
    async fn persist_provider_suggestion(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        binding: &AiUiIntentTypeBinding,
    ) -> Result<AiPersistedUiIntent, AiError> {
        if result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || !result.tool_calls().is_empty()
            || result.usage().runs != 1
        {
            return Err(AiError::Conflict);
        }
        let envelope = extract_envelope(result, self.limits.maximum_envelope_bytes)?;
        if envelope.format_version != 1 {
            return Err(AiError::InvalidInput(
                "unsupported UI intent envelope version".to_owned(),
            ));
        }
        let intent_type = AiUiIntentTypeId::parse(envelope.intent_type)
            .map_err(|_| AiError::InvalidInput("invalid UI intent type".to_owned()))?;
        let mut intent = self.catalog.validate_bound(
            binding,
            AiUiIntentDraft {
                intent_type,
                payload: envelope.payload,
            },
        )?;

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
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let source_hash = source_hash(lease, result, binding, &intent.payload)?;
        let intent_id = derived_uuid(b"graphql-orm-ai/ui-intent/session/v1\0", &source_hash);
        let inbox_event_id = derived_uuid(b"graphql-orm-ai/ui-intent/inbox/v1\0", &source_hash);
        intent.id = intent_id;
        let correlation_id = format!("ui-intent:{}", hex::encode(source_hash));
        let payload = json!({
            "formatVersion": 1,
            "intentId": intent_id,
            "runId": lease.run_id().0,
            "providerKind": result.provider_kind().as_str(),
            "providerModel": result.provider_model(),
            "providerResponseId": result.provider_response_id(),
            "budgetReservationId": result.budget_reservation_id().0,
            "intentType": binding.intent_type.as_str(),
            "descriptorFingerprint": binding.descriptor_fingerprint,
            "payload": intent.payload,
            "sourceHash": hex::encode(source_hash),
        });
        let protected_payload = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    intent_id,
                    "protected_payload",
                    &scope,
                ),
                payload,
            )
            .await?;
        let protected_inbox_payload = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({
                    "formatVersion": 1,
                    "sessionId": lease.session_id().0,
                    "runId": lease.run_id().0,
                    "intentId": intent_id,
                    "intentType": binding.intent_type.as_str(),
                    "descriptorFingerprint": binding.descriptor_fingerprint,
                }),
            )
            .await?;
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        if current.reference() != principal.reference() || current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        let (lease, event_sequence) = self
            .run_service
            .append_ui_intent_event(
                lease,
                PreparedUiIntentEvent {
                    id: intent_id,
                    inbox_event_id,
                    protected_payload,
                    protected_inbox_payload,
                    correlation_id,
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    provider_response_id: result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: result.budget_reservation_id().0,
                    usage: result.usage(),
                    cached_input_tokens: result.cached_input_tokens(),
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: scope.kind,
                    expected_scope_id: scope.id,
                    expected_tenant_id: scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedUiIntent::new(intent, event_sequence, lease))
    }
}
