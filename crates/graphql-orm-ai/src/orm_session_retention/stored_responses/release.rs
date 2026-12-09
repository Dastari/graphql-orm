//! Transactional release of retained provider responses once a deleting
//! session's purge cutoff has passed.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, OrderDirection, TransactionMode};
use uuid::Uuid;

use super::super::service::OrmAiSessionRetentionService;
use super::super::support::retention_query_page_size;
use super::super::validation::{session_scope, valid_policy, validate_session};
use super::state::{DELETE_REQUIRED, retained_for_session};
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiRetentionPolicyRecord, AiRetentionPolicyRecordWhereInput, AiSessionRecord,
    AiStoredProviderResponseRecord, AiStoredProviderResponseRecordOrderByInput,
    UpdateAiStoredProviderResponseRecordInput,
};

impl OrmAiSessionRetentionService {
    /// Releases a deleting session's retained responses for deletion once
    /// the session's purge cutoff has passed. Returns how many rows it
    /// released; one bounded page per call.
    pub(in crate::orm_session_retention) async fn release_stored_provider_responses(
        &self,
        session_id: Uuid,
        now: i64,
    ) -> Result<usize, AiError> {
        let page = retention_query_page_size(&self.database)?;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let Some(session) = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                    else {
                        return Ok(0);
                    };
                    validate_session(&session)?;
                    if session.state != "deleting" {
                        return Ok(0);
                    }
                    let deleted_at = session
                        .deleted_at
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let scope = session_scope(&session);
                    let scope_key = crate::ai_scope_key(&scope);
                    let policies = tx
                        .query::<AiRetentionPolicyRecord>()
                        .filter(AiRetentionPolicyRecordWhereInput {
                            scope_key: Some(StringFilter {
                                eq: Some(scope_key.clone()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let [policy] = policies.as_slice() else {
                        return Ok(0);
                    };
                    if !valid_policy(policy, &scope, &scope_key)
                        || deleted_at
                            .checked_add(policy.deleted_content_purge_seconds)
                            .is_none_or(|cutoff| cutoff > now)
                    {
                        return Ok(0);
                    }
                    let rows = tx
                        .query::<AiStoredProviderResponseRecord>()
                        .filter(retained_for_session(session_id))
                        .order_by(AiStoredProviderResponseRecordOrderByInput {
                            created_at: Some(OrderDirection::Asc),
                        })
                        .internal_limit(page)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let mut released = 0_usize;
                    for row in rows {
                        let outcome = tx
                            .compare_and_swap::<AiStoredProviderResponseRecord>(
                                &row.id,
                                row.row_version,
                                retained_for_session(session_id),
                                UpdateAiStoredProviderResponseRecordInput {
                                    cleanup_state: Some(DELETE_REQUIRED.to_owned()),
                                    cleanup_next_attempt_at: Some(Some(now)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        released += 1;
                    }
                    Ok(released)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
