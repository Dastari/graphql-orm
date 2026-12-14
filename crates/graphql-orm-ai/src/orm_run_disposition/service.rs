//! Generated-ORM owner-authorized failure-disposition service.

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

use super::limits::AiRunDispositionLimits;
use super::mapping::{disposition_refusal, disposition_view};
use super::transaction::{PreparedDisposition, commit_disposition};
use crate::AiOrmBackend;
use crate::orm_runs::retry_transaction;
use crate::orm_sessions::map_protection;
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
};
use crate::persistence::{AiRunFailureDispositionRecord, AiRunRecord, AiSessionRecord};
use crate::{
    AcknowledgeAiRunFailureInput, AiAccessPolicy, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtector, AiError, AiRunDisposition,
    AiRunDispositionService, AiRunDispositionView, AiRunState, AiRunTerminalEvent, AiScope,
    AiSessionAction, AiSessionId, RetryAiRunInput,
};

/// Generated-ORM failure-disposition service for application hosts.
///
/// Request methods refuse a sessionless or session-bound delegated credential
/// with [`AiError::ReauthorizationFailed`] before any read or write: resolving
/// such a credential would yield the full user behind it.
pub struct OrmAiRunDispositionService {
    database: Database<AiOrmBackend>,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    clock: Arc<dyn Clock>,
    limits: AiRunDispositionLimits,
    run_authorization: Option<Arc<crate::AiRunAuthorization>>,
    principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
}

impl OrmAiRunDispositionService {
    /// Creates an owner-authorized failure-disposition service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        clock: Arc<dyn Clock>,
        limits: AiRunDispositionLimits,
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
            run_authorization: None,
            principal_projection: None,
        }
    }

    /// Stamps the host's verified namespace into the reference this service
    /// resolves for each caller and persists on an explicit retry. Must match the projection installed on the
    /// session service. Without it the reference is `principal.reference()`.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Opts explicit retries into the host's bounded run-authorization policy.
    /// Acknowledgement never issues a new authorization or refreshes the source run.
    #[must_use]
    pub fn with_run_authorization(mut self, authorization: Arc<crate::AiRunAuthorization>) -> Self {
        self.run_authorization = Some(authorization);
        self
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

    /// Runs the shared admission, idempotency, and durable write path.
    async fn dispose(
        &self,
        principal: &AuthPrincipal,
        session_id: Uuid,
        run_id: Uuid,
        client_request_id: Uuid,
        disposition: AiRunDisposition,
    ) -> Result<AiRunDispositionView, AiError> {
        if session_id.is_nil() || run_id.is_nil() || client_request_id.is_nil() {
            return Err(AiError::InvalidInput(
                "invalid run disposition identity".to_owned(),
            ));
        }
        let requested_reference = crate::principal_projection::request_admission_reference(
            self.principal_projection.as_deref(),
            principal,
        )?;
        let current = self.resolve_current(&requested_reference).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        self.authorize(&current, &session).await?;

        // Idempotent replay: the same key returns the original decision without
        // authoring a second run.
        if let Some(existing) =
            AiRunFailureDispositionRecord::find_by_id(&self.database, &client_request_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
        {
            if existing.session_id != session.id || existing.source_run_id != run_id {
                return Err(AiError::Conflict);
            }
            return disposition_view(&existing);
        }

        let run = AiRunRecord::find_by_id(&self.database, &run_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .filter(|run| run.session_id == session.id)
            .ok_or(AiError::NotFound)?;
        let state = AiRunState::from_persisted(&run.state).ok_or(AiError::PersistenceFailed)?;
        let terminal = match state {
            AiRunState::Failed => AiRunTerminalEvent::Failed,
            AiRunState::RecoveryRequired => AiRunTerminalEvent::RecoveryRequired,
            AiRunState::Cancelled => AiRunTerminalEvent::Cancelled,
            _ => {
                return Err(disposition_refusal(
                    disposition,
                    crate::AiRunRetryRefusal::NotFailed,
                ));
            }
        };

        // Reauthorize immediately before the durable write so a revocation
        // between the read and the commit cannot be used.
        let current = self.resolve_current(&requested_reference).await?;
        self.authorize(&current, &session).await?;
        let scope = record_scope(&session);
        let policy = self
            .protection_policy
            .resolve(current.principal(), &scope)
            .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        // The retry runs under the current principal, not the one the source
        // run captured. A stale reference must never be resurrected.
        let retry_run_id = matches!(disposition, AiRunDisposition::Retried).then(Uuid::new_v4);
        let reference = match (&self.run_authorization, retry_run_id) {
            (Some(authorization), Some(retry_id)) => {
                authorization
                    .issue(principal, current.reference(), session_id, retry_id)
                    .await?
            }
            _ => current.reference().clone(),
        };
        let principal_reference =
            serde_json::to_value(reference).map_err(|_| AiError::PersistenceFailed)?;
        let (principal_kind, principal_subject) = principal_identity(current.principal());
        let principal_subject = principal_subject.to_owned();

        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let event_type = match disposition {
            AiRunDisposition::Retried => "run_retry_queued",
            AiRunDisposition::Acknowledged => "run_failure_acknowledged",
        };
        let identifiers = json!({
            "sessionId": session_id,
            "sourceRunId": run_id,
            "retryRunId": retry_run_id,
            "clientRequestId": client_request_id,
            "disposition": disposition.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                "graphql_orm_ai_session_events",
                event_id,
                &scope,
                identifiers.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                "graphql_orm_ai_inbox_events",
                inbox_event_id,
                &scope,
                identifiers,
            )
            .await?;

        let now = self
            .clock
            .now()
            .replace_nanosecond(0)
            .unwrap_or_else(|_| self.clock.now());
        let now_unix = now.unix_timestamp();
        let input_message_id = run.input_message_id;
        let source_state = run.state.clone();
        let source_outcome_code = run.error_code.clone();
        let expected_run = run.clone();
        let owner_kind = principal_kind;
        let owner_subject = principal_subject;
        let filtering_excluded = if matches!(disposition, AiRunDisposition::Retried) {
            crate::orm_runs::recovery_filtering_excluded(&self.database).await
        } else {
            false
        };
        let prepared = PreparedDisposition {
            session_id,
            run_id,
            client_request_id,
            disposition,
            terminal,
            retry_run_id,
            input_message_id,
            expected_run,
            source_state,
            source_outcome_code,
            owner_kind,
            owner_subject,
            principal_reference,
            event_id,
            inbox_event_id,
            event_type,
            protected_event,
            protected_inbox_event,
            now_unix,
            filtering_excluded,
        };

        let record = retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            let prepared = prepared.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move { commit_disposition(tx, prepared).await })
                })
        })
        .await
        .map_err(map_transaction)?
        .map_err(|reason| disposition_refusal(disposition, reason))?;
        disposition_view(&record)
    }
}

#[async_trait]
impl AiRunDispositionService for OrmAiRunDispositionService {
    async fn retry_run(
        &self,
        principal: &AuthPrincipal,
        input: RetryAiRunInput,
    ) -> Result<AiRunDispositionView, AiError> {
        self.dispose(
            principal,
            input.session_id,
            input.run_id,
            input.client_request_id,
            AiRunDisposition::Retried,
        )
        .await
    }

    async fn acknowledge_run_failure(
        &self,
        principal: &AuthPrincipal,
        input: AcknowledgeAiRunFailureInput,
    ) -> Result<AiRunDispositionView, AiError> {
        self.dispose(
            principal,
            input.session_id,
            input.run_id,
            input.client_request_id,
            AiRunDisposition::Acknowledged,
        )
        .await
    }
}
