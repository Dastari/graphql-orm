use std::sync::Arc;

use agql_auth::{AuthPrincipal, Clock};
use async_trait::async_trait;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;

use super::limits::AiSessionTriageLimits;
use super::mutations::TriageMutation;
use super::views::is_owner;
use crate::AiOrmBackend;
use crate::orm_support::{map_orm, record_scope};
use crate::persistence::AiSessionRecord;
use crate::{
    AiAccessPolicy, AiError, AiScope, AiSessionAction, AiSessionId, AiSessionTriageFilterInput,
    AiSessionTriagePage, AiSessionTriageService, AiSessionTriageView, AiSessionVisitView,
    MarkAiSessionUnreadInput, MarkAiSessionVisitedInput, PinAiSessionInput, SettleAiSessionInput,
    SnoozeAiSessionInput, UnpinAiSessionInput, UnsettleAiSessionInput, UnsnoozeAiSessionInput,
};

/// Concrete ORM-backed per-principal session triage and visit/unread service.
///
/// Every user-facing method refuses delegated or sessionless credentials before
/// any policy check, read, or write, binds all triage and visit rows strictly
/// to the authenticated principal's exact `(kind, subject)`, and enforces host
/// [`AiAccessPolicy`] plus session ownership before exposing or mutating state.
///
/// Lightweight visit/unread updates touch only `graphql_orm_ai_session_visits`
/// and never modify `AiSessionRecord` timestamps, durable stream heads, or
/// session event logs.
pub struct OrmAiSessionTriageService {
    pub(super) database: Database<AiOrmBackend>,
    /// The handle the host supplied, returned by `database()`.
    host_database: Database<AiOrmBackend>,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    clock: Arc<dyn Clock>,
    pub(super) limits: AiSessionTriageLimits,
}

impl OrmAiSessionTriageService {
    /// Creates a durable per-principal session triage and visit service.
    pub fn new(
        database: Database<AiOrmBackend>,
        access_policy: Arc<dyn AiAccessPolicy>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let host_database = database.clone();
        let database = crate::custody_field_policy::custody_database(database);
        Self {
            database,
            host_database,
            access_policy,
            clock,
            limits: AiSessionTriageLimits::default(),
        }
    }

    /// Overrides bounded service limits.
    #[must_use]
    pub fn with_limits(mut self, limits: AiSessionTriageLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the host-supplied ORM database handle.
    #[allow(clippy::misnamed_getters)]
    pub fn database(&self) -> &Database<AiOrmBackend> {
        &self.host_database
    }

    pub(super) fn now_unix(&self) -> i64 {
        self.clock.now().unix_timestamp()
    }

    async fn require_session_policy(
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

    async fn require_scope_policy(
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

    pub(super) async fn visible_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<Option<AiSessionRecord>, AiError> {
        self.require_session_policy(principal, session_id, action)
            .await?;
        let Some(record) = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        if !is_owner(principal, &record) || record.deleted_at.is_some() {
            return Ok(None);
        }
        self.require_scope_policy(principal, &record_scope(&record), action)
            .await?;
        Ok(Some(record))
    }

    pub(super) async fn visible_session_for_batch(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> Result<Option<AiSessionRecord>, AiError> {
        if !self
            .access_policy
            .can_access_session(principal, session_id, action)
            .await
            .is_allowed()
        {
            return Ok(None);
        }
        let Some(record) = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
        else {
            return Ok(None);
        };
        if !is_owner(principal, &record) || record.deleted_at.is_some() {
            return Ok(None);
        }
        if !self
            .access_policy
            .can_access_scope(principal, &record_scope(&record), action)
            .await
            .is_allowed()
        {
            return Ok(None);
        }
        Ok(Some(record))
    }
}

#[async_trait]
impl AiSessionTriageService for OrmAiSessionTriageService {
    async fn session_triage(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionTriageView>, AiError> {
        self.session_triage_impl(principal, session_id).await
    }

    async fn sessions_triage(
        &self,
        principal: &AuthPrincipal,
        session_ids: Vec<AiSessionId>,
    ) -> Result<Vec<AiSessionTriageView>, AiError> {
        self.sessions_triage_impl(principal, session_ids).await
    }

    async fn list_triage_sessions(
        &self,
        principal: &AuthPrincipal,
        filter: AiSessionTriageFilterInput,
        limit: i64,
    ) -> Result<AiSessionTriagePage, AiError> {
        self.list_triage_sessions_impl(principal, filter, limit)
            .await
    }

    async fn settle_session(
        &self,
        principal: &AuthPrincipal,
        input: SettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Settle,
        )
        .await
    }

    async fn unsettle_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsettleAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unsettle,
        )
        .await
    }

    async fn pin_session(
        &self,
        principal: &AuthPrincipal,
        input: PinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.pin_session_impl(principal, input).await
    }

    async fn unpin_session(
        &self,
        principal: &AuthPrincipal,
        input: UnpinAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unpin,
        )
        .await
    }

    async fn snooze_session(
        &self,
        principal: &AuthPrincipal,
        input: SnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.snooze_session_impl(principal, input).await
    }

    async fn unsnooze_session(
        &self,
        principal: &AuthPrincipal,
        input: UnsnoozeAiSessionInput,
    ) -> Result<AiSessionTriageView, AiError> {
        self.mutate_active_triage(
            principal,
            AiSessionId(input.session_id),
            TriageMutation::Unsnooze,
        )
        .await
    }

    async fn mark_session_visited(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionVisitedInput,
    ) -> Result<AiSessionVisitView, AiError> {
        self.mark_session_visited_impl(principal, input).await
    }

    async fn mark_session_unread(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionUnreadInput,
    ) -> Result<AiSessionVisitView, AiError> {
        self.mark_session_unread_impl(principal, input).await
    }
}
