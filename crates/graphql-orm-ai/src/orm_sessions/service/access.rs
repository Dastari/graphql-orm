//! Scope/session access policy enforcement and owner-visible session lookup.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;

use super::super::support::is_owner;
use super::types::OrmAiSessionService;
use crate::orm_support::{map_orm, record_scope};
use crate::persistence::AiSessionRecord;
use crate::{AiError, AiScope, AiSessionAction, AiSessionId};

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn require_scope(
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

    pub(in crate::orm_sessions) async fn require_session_policy(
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

    pub(in crate::orm_sessions) async fn visible_session(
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
}
