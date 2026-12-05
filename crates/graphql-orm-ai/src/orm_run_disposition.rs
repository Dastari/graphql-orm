//! ORM-backed owner-authorized disposition of failed runs.

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::retry_transaction;
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
};
use std::sync::Arc;

use agql_auth::{
    AuthPrincipal, Clock, CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal,
};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::{
    run_consequential_tool_dispatch_possible, run_produced_assistant_output,
    run_provider_dispatch_possible,
};
use crate::orm_sessions::map_protection;
use crate::persistence::*;
use crate::{
    AcknowledgeAiRunFailureInput, AiAccessPolicy, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtector, AiError, AiRunDisposition,
    AiRunDispositionService, AiRunDispositionView, AiRunRetryAdmission, AiRunRetryEvidence,
    AiRunState, AiRunTerminalEvent, AiScope, AiSessionAction, AiSessionId, AiSessionWakeup,
    RetryAiRunInput, classify_run_retry,
};

/// Deployment bounds for owner disposition and current-principal freshness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiRunDispositionLimits {
    maximum_principal_age: Duration,
}

impl AiRunDispositionLimits {
    /// Creates validated disposition bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for a non-positive or
    /// longer-than-one-hour principal age.
    pub fn new(maximum_principal_age: Duration) -> Result<Self, AiError> {
        if !maximum_principal_age.is_positive() || maximum_principal_age > Duration::hours(1) {
            return Err(AiError::InvalidConfiguration(
                "invalid run disposition limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_principal_age,
        })
    }
}

impl Default for AiRunDispositionLimits {
    fn default() -> Self {
        Self {
            maximum_principal_age: Duration::minutes(5),
        }
    }
}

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
        let owner_kind = principal_kind.clone();
        let owner_subject = principal_subject.clone();

        let record = retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            let expected_run = expected_run.clone();
            let owner_kind = owner_kind.clone();
            let owner_subject = owner_subject.clone();
            let principal_reference = principal_reference.clone();
            let protected_event = protected_event.clone();
            let protected_inbox_event = protected_inbox_event.clone();
            let source_outcome_code = source_outcome_code.clone();
            let source_state = source_state.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    let principal_reference = principal_reference.clone();
                    let protected_event = protected_event.clone();
                    let protected_inbox_event = protected_inbox_event.clone();
                    let owner_kind = owner_kind.clone();
                    let owner_subject = owner_subject.clone();
                    let source_state = source_state.clone();
                    let source_outcome_code = source_outcome_code.clone();
                    let expected_run = expected_run.clone();
                    Box::pin(async move {
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if !matches!(session.state.as_str(), "active")
                            || session.deleted_at.is_some()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let run = tx
                            .find_by_id::<AiRunRecord>(&run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        // The run must not have changed between admission and the
                        // commit; a terminal run should be immutable, and anything
                        // else means the decision was made against stale evidence.
                        if run != expected_run {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        // At most one disposition wins per source run.
                        let existing = tx
                            .query::<AiRunFailureDispositionRecord>()
                            .filter(AiRunFailureDispositionRecordWhereInput {
                                source_run_id: Some(UuidFilter {
                                    eq: Some(run_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !existing.is_empty() {
                            // No writes precede this refusal. Carry the closed reason
                            // through a successful read-only transaction; commit failures
                            // still use the ordinary persistence error path.
                            return Ok(Err(crate::AiRunRetryRefusal::AlreadyDisposed));
                        }

                        if let Some(retry_run_id) = retry_run_id {
                            // Re-decide admission from committed rows inside the
                            // same transaction that authors the new run.
                            let evidence = AiRunRetryEvidence {
                                terminal,
                                produced_assistant_output: run_produced_assistant_output(
                                    tx, session_id, run_id,
                                )
                                .await?,
                                provider_dispatch_possible: run_provider_dispatch_possible(
                                    tx, run_id,
                                )
                                .await?,
                                consequential_tool_dispatch_possible:
                                    run_consequential_tool_dispatch_possible(tx, run_id).await?,
                            };
                            let admission = classify_run_retry(evidence, run.error_code.as_deref());
                            if admission != AiRunRetryAdmission::Allowed {
                                return Ok(Err(crate::AiRunRetryRefusal::from_admission(
                                    admission,
                                )
                                .expect("refusing admission has a reason")));
                            }
                            let message = tx
                                .find_by_id::<AiMessageRecord>(&input_message_id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                            // Retry reuses the durable user message; it never
                            // rewrites one, and it refuses a purged one because the
                            // prompt no longer exists.
                            if message.session_id != session_id
                                || message.message_role != "user"
                                || message.content_purged_at.is_some()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            tx.insert::<AiRunRecord>(CreateAiRunRecordInput {
                                recovery_epoch_id: None,
                                execution_selection: run.execution_selection.clone(),
                                id: retry_run_id,
                                session_id,
                                input_message_id,
                                principal_reference,
                                state: AiRunState::Queued.as_str().to_owned(),
                                attempt_id: None,
                                lease_owner: None,
                                lease_generation: 0,
                                lease_expires_at: None,
                                lease_heartbeat_at: None,
                                retry_count: 0,
                                next_attempt_at: Some(now_unix),
                                error_code: None,
                                latest_checkpoint_id: None,
                                cancellation_request_id: None,
                                cancellation_requested_at: None,
                                recovery_examined_at: 0,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        }

                        let sequence = session
                            .stream_head
                            .checked_add(1)
                            .filter(|sequence| *sequence <= i64::from(i32::MAX))
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if !matches!(
                            tx.compare_and_swap::<AiSessionRecord>(
                                &session.id,
                                session.row_version,
                                AiSessionRecordWhereInput::default(),
                                UpdateAiSessionRecordInput {
                                    stream_head: Some(sequence),
                                    last_activity_at: Some(now_unix),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let record = tx
                            .insert::<AiRunFailureDispositionRecord>(
                                CreateAiRunFailureDispositionRecordInput {
                                    id: client_request_id,
                                    session_id,
                                    source_run_id: run_id,
                                    input_message_id,
                                    disposition: disposition.as_str().to_owned(),
                                    retry_run_id,
                                    source_state,
                                    source_outcome_code,
                                    principal_kind: owner_kind.clone(),
                                    principal_subject: owner_subject.clone(),
                                    decided_at: now_unix,
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event_id,
                            session_id,
                            sequence,
                            event_type: event_type.to_owned(),
                            run_id: Some(run_id),
                            causation_id: Some(client_request_id.to_string()),
                            correlation_id: client_request_id.to_string(),
                            protected_payload: protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id,
                            sequence,
                        });
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: inbox_event_id,
                                principal_kind: owner_kind,
                                principal_subject: owner_subject,
                                scope: AiScope {
                                    kind: session.scope_kind.clone(),
                                    id: session.scope_id.clone(),
                                    tenant_id: session.tenant_id.clone(),
                                },
                                session_id,
                                event_type: event_type.to_owned(),
                                protected_payload: protected_inbox_event,
                                created_at: now_unix,
                            },
                        )
                        .await?;
                        if disposition == AiRunDisposition::Retried {
                            crate::orm_support::heap_future(|| {
                                crate::orm_session_triage::on_user_input_queued(
                                    tx, &session, now_unix,
                                )
                            })
                            .await?;
                        }
                        Ok(Ok(record))
                    })
                })
        })
        .await
        .map_err(map_transaction)?
        .map_err(|reason| disposition_refusal(disposition, reason))?;
        disposition_view(&record)
    }
}

fn disposition_refusal(disposition: AiRunDisposition, reason: crate::AiRunRetryRefusal) -> AiError {
    match disposition {
        AiRunDisposition::Retried => reason.into_error(),
        AiRunDisposition::Acknowledged => AiError::Conflict,
    }
}

fn disposition_view(
    record: &AiRunFailureDispositionRecord,
) -> Result<AiRunDispositionView, AiError> {
    Ok(AiRunDispositionView {
        session_id: record.session_id,
        run_id: record.source_run_id,
        client_request_id: record.id,
        disposition: AiRunDisposition::from_persisted(&record.disposition)
            .ok_or(AiError::PersistenceFailed)?,
        retry_run_id: record.retry_run_id,
        input_message_id: record.input_message_id,
        decided_at: record.decided_at,
    })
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
