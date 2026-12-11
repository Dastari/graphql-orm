//! Session authorization, visibility, inbox watermark, and content protection helpers.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;

use super::service::OrmAiSessionService;
use super::support::{is_owner, map_protection};
use crate::orm_support::{map_orm, map_transaction, record_scope};
use crate::persistence::{AiInboxStreamRecord, AiSessionRecord};
use crate::{
    AiContentProtectionPolicy, AiError, AiScope, AiSessionAction, AiSessionId,
    ContentProtectionContext, ProtectedContentEnvelope,
};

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

    /// Returns the session's current durable stream head for an authorized
    /// owner, or `None` when the session is not visible.
    ///
    /// This is the bounded head-sequence read used as the durable fallback for
    /// live delivery. It exists so a subscriber does not depend solely on the
    /// process-local wakeup channel: a dropped or missed in-process hint is
    /// otherwise unrecoverable. It reads one row and opens no protected
    /// content.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for a policy denial or persistence
    /// failure.
    pub async fn session_stream_head(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<i64>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        Ok(self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
            .map(|record| record.stream_head))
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
