//! Generated-ORM owner-authorized run cancellation service.

use std::sync::Arc;

use agql_auth::{
    AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use serde_json::json;
use uuid::Uuid;

use super::limits::AiRunCancellationLimits;
use super::transaction::{PreparedCancellation, commit_cancellation};
use crate::AiOrmBackend;
use crate::orm_runs::retry_transaction;
use crate::orm_sessions::map_protection;
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
};
use crate::persistence::{AiRunRecord, AiSessionRecord};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiError, AiRunCancellationHub, AiRunCancellationService,
    AiRunCancellationView, AiRunState, AiScope, AiSessionAction, AiSessionId, CancelAiRunInput,
};

/// Generated-ORM cancellation service for application hosts.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
pub struct OrmAiRunCancellationService {
    database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    clock: Arc<dyn Clock>,
    limits: AiRunCancellationLimits,
    hub: Arc<AiRunCancellationHub>,
    principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiRunCancellationService {
    /// Creates an owner-authorized cancellation service.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        limits: AiRunCancellationLimits,
        hub: Arc<AiRunCancellationHub>,
    ) -> Self {
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            access_policy,
            protection_policy,
            content_protector,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            clock,
            limits,
            hub,
            principal_projection: None,
        }
    }

    /// Stamps the host's verified namespace into the reference this service
    /// resolves for each caller. Must match the projection installed on the
    /// session service. Without it the reference is `principal.reference()`.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Returns the process-local hub that should also be installed on the run
    /// service used by coordinators.
    pub fn cancellation_hub(&self) -> Arc<AiRunCancellationHub> {
        self.hub.clone()
    }

    async fn resolve_current(
        &self,
        reference: &PrincipalReference,
    ) -> Result<ResolvedPrincipal, AiError> {
        let resolved = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if resolved.reference() != reference
            || resolved.resolved_at() > now
            || now - resolved.resolved_at() >= self.limits.maximum_principal_age
            || reference
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(resolved)
    }

    async fn authorize(
        &self,
        resolved: &ResolvedPrincipal,
        session: &AiSessionRecord,
    ) -> Result<(), AiError> {
        let principal = resolved.principal();
        let (kind, subject) = principal_identity(principal);
        if session.owner_principal_kind != kind
            || session.owner_subject != subject
            || session.deleted_at.is_some()
        {
            return Err(AiError::NotFound);
        }
        let scope = record_scope(session);
        if !self
            .access_policy
            .can_access_session(principal, AiSessionId(session.id), AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
                .can_access_scope(principal, &scope, AiSessionAction::Write)
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        entity: &str,
        row_id: Uuid,
        scope: &AiScope,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(
                policy,
                &content_context(entity, row_id, "protected_payload", scope),
                value,
            )
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}

#[async_trait]
impl AiRunCancellationService for OrmAiRunCancellationService {
    async fn request_cancellation(
        &self,
        principal: &AuthPrincipal,
        input: CancelAiRunInput,
    ) -> Result<AiRunCancellationView, AiError> {
        if input.session_id.is_nil() || input.run_id.is_nil() || input.client_request_id.is_nil() {
            return Err(AiError::InvalidInput(
                "invalid run cancellation identity".to_owned(),
            ));
        }
        let requested_reference = crate::principal_projection::request_admission_reference(
            self.principal_projection.as_deref(),
            principal,
        )?;
        let current =
            crate::orm_support::heap_future(|| self.resolve_current(&requested_reference)).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &input.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        crate::orm_support::heap_future(|| self.authorize(&current, &session)).await?;
        let run = AiRunRecord::find_by_id(&self.database, &input.run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .filter(|run| run.session_id == session.id)
            .ok_or(AiError::NotFound)?;
        let duplicate = run.state == AiRunState::Cancelled.as_str()
            && run.cancellation_request_id == Some(input.client_request_id);
        let state = AiRunState::from_persisted(&run.state).ok_or(AiError::PersistenceFailed)?;
        if state.is_terminal() && !duplicate {
            return Err(AiError::Conflict);
        }

        let current =
            crate::orm_support::heap_future(|| self.resolve_current(&requested_reference)).await?;
        crate::orm_support::heap_future(|| self.authorize(&current, &session)).await?;
        let scope = record_scope(&session);
        let policy = crate::orm_support::heap_future(|| {
            self.protection_policy.resolve(current.principal(), &scope)
        })
        .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        let request_event_id = Uuid::new_v4();
        let final_event_id = Uuid::new_v4();
        let request_inbox_event_id = Uuid::new_v4();
        let final_inbox_event_id = Uuid::new_v4();
        let identifiers = json!({
            "sessionId": input.session_id,
            "runId": input.run_id,
            "clientRequestId": input.client_request_id,
        });
        let request_payload = crate::orm_support::heap_future(|| {
            self.protect(
                &policy,
                "graphql_orm_ai_session_events",
                request_event_id,
                &scope,
                json!({"cancellation": identifiers, "state": "requested"}),
            )
        })
        .await?;
        let final_payload = crate::orm_support::heap_future(|| {
            self.protect(
                &policy,
                "graphql_orm_ai_session_events",
                final_event_id,
                &scope,
                json!({"cancellation": identifiers, "state": "cancelled"}),
            )
        })
        .await?;
        let request_inbox_payload = crate::orm_support::heap_future(|| {
            self.protect(
                &policy,
                "graphql_orm_ai_inbox_events",
                request_inbox_event_id,
                &scope,
                json!({"sessionId": input.session_id, "runId": input.run_id, "state": "requested"}),
            )
        })
        .await?;
        let final_inbox_payload = crate::orm_support::heap_future(|| {
            self.protect(
                &policy,
                "graphql_orm_ai_inbox_events",
                final_inbox_event_id,
                &scope,
                json!({"sessionId": input.session_id, "runId": input.run_id, "state": "cancelled"}),
            )
        })
        .await?;
        let (principal_kind, principal_subject) = principal_identity(current.principal());
        let principal_subject = principal_subject.to_owned();
        let now = self
            .clock
            .now()
            .replace_nanosecond(0)
            .unwrap_or_else(|_| self.clock.now());
        let now_unix = now.unix_timestamp();
        let maximum_active_tool_calls = self.limits.maximum_active_tool_calls;
        let session_id = input.session_id;
        let run_id = input.run_id;
        let client_request_id = input.client_request_id;
        let filtering_excluded = crate::orm_runs::recovery_filtering_excluded(&self.database).await;
        let prepared = PreparedCancellation {
            session_id,
            run_id,
            client_request_id,
            principal_kind,
            principal_subject,
            scope,
            request_event_id,
            final_event_id,
            request_inbox_event_id,
            final_inbox_event_id,
            request_payload,
            final_payload,
            request_inbox_payload,
            final_inbox_payload,
            now_unix,
            maximum_active_tool_calls,
            filtering_excluded,
        };
        let (view, missing_rows) =
            retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
                let prepared = prepared.clone();
                self.database
                    .transaction(TransactionMode::StateMachine, move |tx| {
                        Box::pin(async move { commit_cancellation(tx, prepared).await })
                    })
            })
            .await
            .map_err(map_transaction)?;
        for missing in missing_rows {
            tracing::warn!(
                run_id = %run_id,
                resource_kind = missing.resource_kind,
                resource_reference = %missing.resource_reference,
                reason_code = missing.reason_code,
                "AI run cancellation skipped a missing linked row"
            );
        }
        self.hub.notify(crate::AiRunId(run_id));
        Ok(view)
    }
}
