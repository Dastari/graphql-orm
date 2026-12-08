use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::support::{is_owner, map_protection};
use super::types::AiSessionServiceLimits;
use crate::AiOrmBackend;
use crate::orm_support::{map_orm, map_transaction, record_scope};
use crate::persistence::{AiInboxStreamRecord, AiSessionRecord};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicy, AiContentProtectionPolicyResolver,
    AiContentProtector, AiConversationBootstrap, AiError, AiMessageBlockView, AiMessageConnection,
    AiScope, AiSessionAction, AiSessionConnection, AiSessionEventPage, AiSessionId,
    AiSessionService, AiSessionView, ContentProtectionContext, CreateAiSessionInput,
    ProtectedContentEnvelope, RenameAiSessionInput, SendAiMessageInput, SendAiMessagePayload,
};

/// Concrete owner-isolated session service using generated ORM repository and
/// transaction APIs only. It never executes backend-specific SQL.
///
/// Every root, including message submission, refuses a sessionless or
/// session-bound delegated credential, and one with no grant kind that carries
/// an actor or exact operation binding, with [`AiError::ReauthorizationFailed`]
/// before any policy call, read or write. Submission persists the caller's
/// reference as the new run's principal, and workers resolve it to the user
/// behind it, so such a credential would otherwise queue a run acting with the
/// full user's authority. The refusal applies whether or not run authorization
/// or submission admission is installed; neither admits these credentials.
pub struct OrmAiSessionService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    pub(super) limits: AiSessionServiceLimits,
    pub(super) run_authorization: Option<Arc<crate::AiRunAuthorization>>,
    pub(super) execution_selection_resolver:
        Option<Arc<dyn crate::AiSessionExecutionSelectionResolver>>,
    pub(super) principal_projection: Option<Arc<crate::AiPrincipalProjection>>,
    pub(super) submission_admission: Option<crate::principal_projection::AiSubmissionAdmission>,
    pub(super) entity_references: Option<crate::AiEntityReferenceRegistry>,
    clock: Arc<dyn agql_auth::Clock>,
}

impl OrmAiSessionService {
    pub(super) async fn inbox_head(&self, kind: &str, subject: &str) -> Result<i64, AiError> {
        let kind = kind.to_owned();
        let subject = subject.to_owned();
        let stream_id = crate::orm_inbox::inbox_stream_id(&kind, &subject);
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let stream = tx
                        .find_by_id::<AiInboxStreamRecord>(&stream_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(stream) = stream else {
                        return Ok(0);
                    };
                    if stream.principal_kind != kind
                        || stream.principal_subject != subject
                        || stream.stream_head < 0
                        || stream.minimum_retained_sequence < 1
                        || stream.minimum_retained_sequence > stream.stream_head.saturating_add(1)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    Ok(stream.stream_head)
                })
            })
            .await
            .map_err(map_transaction)
    }

    /// Creates a durable session service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            host_database,
            database,
            access_policy,
            protection_policy,
            content_protector,
            limits: AiSessionServiceLimits::default(),
            run_authorization: None,
            execution_selection_resolver: None,
            principal_projection: None,
            submission_admission: None,
            entity_references: None,
            clock: Arc::new(agql_auth::SystemClock),
        }
    }

    /// Overrides the clock used to stamp persisted session, message, and
    /// initial run scheduling timestamps (`next_attempt_at`, `created_at`,
    /// `last_activity_at`).
    ///
    /// Defaults to [`agql_auth::SystemClock`] when not called. Sharing one
    /// clock across `OrmAiSessionService` and [`crate::OrmAiRunService`]
    /// keeps new runs claimable exactly when the run service's clock says
    /// they are due.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn agql_auth::Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub(super) fn now_unix_seconds(&self) -> i64 {
        self.clock.now().unix_timestamp()
    }

    /// Accepts per-message entity references of the registry's kinds.
    ///
    /// Without a registry, a message that carries any reference is rejected
    /// with [`AiError::InvalidInput`]. With one, each reference is resolved by
    /// the registry's host hook as the sending principal, after the session's
    /// write policy and ownership are established and before anything is
    /// stored. A reference never grants access: one that resolves to nothing,
    /// is denied or fails is stored without data and reported as a notice.
    #[must_use]
    pub fn with_entity_references(mut self, registry: crate::AiEntityReferenceRegistry) -> Self {
        self.entity_references = Some(registry);
        self
    }

    /// Installs the single host admission boundary for generic and host session creation.
    /// Explicit selections are refused without it. Legacy unbound sessions are
    /// never assigned the current default during message submission.
    #[must_use]
    pub fn with_execution_selection_resolver(
        mut self,
        resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
    ) -> Self {
        self.execution_selection_resolver = Some(resolver);
        self
    }

    /// Overrides bounded service limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiSessionServiceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Opts new runs into the host's explicit, bounded run-authorization policy.
    /// Existing runs and ordinary session reads retain their original authority.
    /// Delegated and sessionless credentials are refused before issuance with
    /// or without it; run authorization is not an opt-in for them.
    #[must_use]
    pub fn with_run_authorization(mut self, authorization: Arc<crate::AiRunAuthorization>) -> Self {
        self.run_authorization = Some(authorization);
        self
    }

    /// Stamps the host's verified namespace into the reference every new run
    /// and its first title work persist. Subscription services built on this
    /// session service apply the same projection. Without it the reference is
    /// `principal.reference()`, unchanged.
    #[must_use]
    pub fn with_principal_projection(
        mut self,
        projection: Arc<crate::AiPrincipalProjection>,
    ) -> Self {
        self.principal_projection = Some(projection);
        self
    }

    /// Strictly resolves each new submission's final reference before any
    /// write. The resolver must return exactly that reference and it must still
    /// be live; otherwise submission fails with
    /// [`AiError::ReauthorizationFailed`] and nothing is stored. Under a strict
    /// host resolver this also refuses a missing projection, because the
    /// unprojected reference does not resolve. A resolver that returns the
    /// reference it was given proves nothing about delegation, so delegated
    /// and sessionless credentials are refused before admission runs.
    #[must_use]
    pub fn with_submission_admission(
        mut self,
        resolver: Arc<dyn agql_auth::CurrentPrincipalResolver>,
        clock: Arc<dyn agql_auth::Clock>,
    ) -> Self {
        self.submission_admission = Some(crate::principal_projection::AiSubmissionAdmission::new(
            resolver, clock,
        ));
        self
    }

    pub(crate) fn principal_projection(&self) -> Option<&crate::AiPrincipalProjection> {
        self.principal_projection.as_deref()
    }

    /// Returns the underlying ORM database handle for schema composition and
    /// host wiring, without exposing a driver pool.
    // The public accessor returns the host's handle; `database` is the
    // crate's internal handle and never leaves the crate.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    /// The crate's internal handle: the host handle behind the custody field policy.
    pub(crate) fn custody_database(&self) -> &Database<AiOrmBackend> {
        &self.database
    }

    pub(super) async fn require_scope(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSessionAction,
    ) -> Result<(), AiError> {
        if self
            .access_policy
            .can_access_scope(principal, scope, action)
            .await
            .is_allowed()
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    pub(super) async fn require_session_policy(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<(), AiError> {
        if self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
        {
            Ok(())
        } else {
            Err(AiError::Forbidden)
        }
    }

    pub(super) async fn visible_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<Option<AiSessionRecord>, AiError> {
        self.require_session_policy(principal, session_id, action)
            .await?;
        let record = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        let Some(record) = record else {
            return Ok(None);
        };
        if !is_owner(principal, &record) || record.deleted_at.is_some() {
            return Ok(None);
        }
        self.require_scope(principal, &record_scope(&record), action)
            .await?;
        Ok(Some(record))
    }

    pub(super) async fn protection_policy(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
    ) -> Result<AiContentProtectionPolicy, AiError> {
        let policy = self.protection_policy.resolve(principal, scope).await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok(policy)
    }

    pub(super) async fn open_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.content_protector
            .open(policy, &context, &envelope)
            .await
            .map_err(map_protection)
    }

    pub(super) async fn protect_value(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(map_protection)?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }
}

#[async_trait]
impl AiSessionService for OrmAiSessionService {
    async fn conversation_bootstrap(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        message_limit: i64,
        terminal_run_limit: i64,
        tool_call_limit: i64,
    ) -> Result<AiConversationBootstrap, AiError> {
        self.conversation_bootstrap_impl(
            principal,
            session_id,
            message_limit,
            terminal_run_limit,
            tool_call_limit,
        )
        .await
    }

    async fn sessions(
        &self,
        principal: &AuthPrincipal,
        page: ValidatedKeysetConnection,
    ) -> Result<AiSessionConnection, AiError> {
        self.sessions_impl(principal, page).await
    }

    async fn session_for_run(
        &self,
        principal: &AuthPrincipal,
        run_id: crate::AiRunId,
    ) -> Result<Option<AiSessionView>, AiError> {
        self.session_for_run_impl(principal, run_id).await
    }

    async fn session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionView>, AiError> {
        self.session_impl(principal, session_id).await
    }

    async fn messages(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiMessageConnection, AiError> {
        self.messages_impl(principal, session_id, page).await
    }

    async fn message_blocks(
        &self,
        principal: &AuthPrincipal,
        message_id: Uuid,
        after_block_index: Option<i64>,
        first: i64,
    ) -> Result<Vec<AiMessageBlockView>, AiError> {
        self.message_blocks_impl(principal, message_id, after_block_index, first)
            .await
    }

    async fn session_event_page(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiSessionEventPage, AiError> {
        self.session_event_page_impl(principal, session_id, after_sequence, first)
            .await
    }

    async fn create_session(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        self.create_session_impl(principal, input).await
    }

    async fn pin_execution_selection(
        &self,
        principal: &AuthPrincipal,
        input: crate::PinAiSessionExecutionSelectionInput,
    ) -> Result<AiSessionView, AiError> {
        self.pin_execution_selection_impl(principal, input).await
    }

    async fn rename_session(
        &self,
        principal: &AuthPrincipal,
        input: RenameAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        self.rename_session_impl(principal, input).await
    }

    async fn archive_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        self.archive_session_impl(principal, session_id).await
    }

    async fn restore_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        self.restore_session_impl(principal, session_id).await
    }

    async fn delete_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<bool, AiError> {
        self.delete_session_impl(principal, session_id).await
    }

    async fn send_message(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError> {
        self.send_message_impl(principal, input).await
    }
}
