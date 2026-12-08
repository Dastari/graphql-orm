use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use uuid::Uuid;

use super::service::OrmAiContextCompactionService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_context_compaction as map_orm;
use crate::persistence::{
    AiContextCheckpointRecord, AiContextCheckpointRecordWhereInput, AiMessageBlockRecord,
    AiMessageBlockRecordWhereInput, AiMessageRecord, AiMessageRecordWhereInput,
};
use crate::{
    AiContentProtectionPolicy, AiError, AiRunLease, AiScope, AiSessionAction,
    ContentProtectionContext, ProtectedContentEnvelope,
};

impl OrmAiContextCompactionService {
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

    pub(super) async fn checkpoints(
        &self,
        session_id: Uuid,
    ) -> Result<Vec<AiContextCheckpointRecord>, AiError> {
        let limit = limit_with_lookahead(self.limits.maximum_checkpoints_per_session)?;
        self.run_service
            .custody_database()
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiContextCheckpointRecord>()
                        .filter(AiContextCheckpointRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn messages(
        &self,
        session_id: Uuid,
        start_sequence: i32,
        through_sequence: i32,
        maximum: usize,
    ) -> Result<Vec<AiMessageRecord>, AiError> {
        let limit = limit_with_lookahead(maximum)?;
        self.run_service
            .custody_database()
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            sequence: Some(IntFilter {
                                gte: Some(start_sequence),
                                lte: Some(through_sequence),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn blocks(
        &self,
        message_id: Uuid,
        maximum: usize,
    ) -> Result<Vec<AiMessageBlockRecord>, AiError> {
        let limit = limit_with_lookahead(maximum)?;
        self.run_service
            .custody_database()
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiMessageBlockRecord>()
                        .filter(AiMessageBlockRecordWhereInput {
                            message_id: Some(UuidFilter {
                                eq: Some(message_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .default_order()
                        .internal_limit(limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)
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

fn limit_with_lookahead(limit: usize) -> Result<i64, AiError> {
    i64::try_from(limit.saturating_add(1))
        .map_err(|_| AiError::InvalidConfiguration("invalid compaction limits".to_owned()))
}

pub(crate) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    crate::content_protection::map_orm_protection_error("context_compaction", error)
}

fn map_transaction(error: TransactionError) -> AiError {
    map_orm(error.public_error().clone())
}
