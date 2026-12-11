use std::collections::{HashMap, HashSet};

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::{TransactionError, TransactionMode};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::service::OrmAiContextCompactionService;
use super::types::AiContextSourceMessage;
use super::validation::{valid_hash, valid_provenance};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_context_compaction as map_orm};
use crate::persistence::{
    AiContextCheckpointRecord, AiContextCheckpointRecordWhereInput, AiMessageBlockRecord,
    AiMessageBlockRecordWhereInput, AiMessageRecord, AiMessageRecordWhereInput,
};
use crate::{
    AiContentProtectionPolicy, AiError, AiScope, ContentProtectionContext, ProtectedContentEnvelope,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredCheckpointPayload {
    pub(super) format_version: u32,
    pub(super) checkpoint_id: Uuid,
    pub(super) session_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) summary: String,
    pub(super) parent: Option<StoredParent>,
    pub(super) source_messages: Vec<AiContextSourceMessage>,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) budget_reservation_id: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct StoredParent {
    pub(super) checkpoint_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
}

impl OrmAiContextCompactionService {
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

    async fn open_checkpoint(
        &self,
        policy: &AiContentProtectionPolicy,
        scope: &AiScope,
        checkpoint: &AiContextCheckpointRecord,
    ) -> Result<StoredCheckpointPayload, AiError> {
        let value = self
            .open_value(
                policy,
                content_context(
                    "graphql_orm_ai_context_checkpoints",
                    checkpoint.id,
                    "protected_summary",
                    scope,
                ),
                &checkpoint.protected_summary,
            )
            .await?;
        let payload: StoredCheckpointPayload =
            serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 1
            || payload.checkpoint_id != checkpoint.id
            || payload.session_id != checkpoint.session_id
            || payload.through_sequence != checkpoint.through_sequence
            || payload.source_hash != checkpoint.source_hash
            || payload.summary.trim().is_empty()
            || payload.summary.len() > self.limits.maximum_summary_bytes
            || payload.source_messages.is_empty()
            || payload.source_messages.len() > self.limits.maximum_source_messages
            || payload.lease_generation <= 0
            || payload.run_id.is_nil()
            || payload.attempt_id.is_nil()
            || payload.budget_reservation_id.is_nil()
            || payload.parent.as_ref().is_some_and(|parent| {
                parent.checkpoint_id.is_nil()
                    || parent.through_sequence <= 0
                    || parent.through_sequence >= checkpoint.through_sequence
                    || !valid_hash(&parent.source_hash)
            })
            || !valid_provenance(
                &payload.source_messages,
                payload.parent.as_ref(),
                payload.through_sequence,
            )
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(payload)
    }

    pub(super) async fn open_checkpoint_chain(
        &self,
        policy: &AiContentProtectionPolicy,
        scope: &AiScope,
        checkpoints: &[AiContextCheckpointRecord],
        latest: &AiContextCheckpointRecord,
    ) -> Result<StoredCheckpointPayload, AiError> {
        let mut by_id = HashMap::with_capacity(checkpoints.len());
        let mut valid_count = 0usize;
        for (index, checkpoint) in checkpoints.iter().enumerate() {
            if checkpoint.invalidated_at.is_none() {
                valid_count = valid_count
                    .checked_add(1)
                    .ok_or(AiError::PersistenceFailed)?;
                if by_id.insert(checkpoint.id, index).is_some() {
                    return Err(AiError::PersistenceFailed);
                }
            }
        }

        let mut visited = HashSet::with_capacity(valid_count);
        let mut current = latest;
        let mut latest_payload = None;
        loop {
            if current.invalidated_at.is_some() || !visited.insert(current.id) {
                return Err(AiError::PersistenceFailed);
            }
            let payload = self.open_checkpoint(policy, scope, current).await?;
            if latest_payload.is_none() {
                latest_payload = Some(payload.clone());
            }
            let Some(parent) = &payload.parent else {
                break;
            };
            let parent_index = *by_id
                .get(&parent.checkpoint_id)
                .ok_or(AiError::PersistenceFailed)?;
            let parent_record = &checkpoints[parent_index];
            if parent_record.through_sequence != parent.through_sequence
                || parent_record.source_hash != parent.source_hash
            {
                return Err(AiError::PersistenceFailed);
            }
            current = parent_record;
        }
        if visited.len() != valid_count {
            return Err(AiError::PersistenceFailed);
        }
        latest_payload.ok_or(AiError::PersistenceFailed)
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
