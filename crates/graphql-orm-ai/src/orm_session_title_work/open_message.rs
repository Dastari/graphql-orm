use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;

use super::records::load_active_claim;
use super::service::OrmAiSessionTitleWorkService;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::canonical_second;
use crate::orm_support::{content_context, map_orm, map_transaction, record_scope};
use crate::persistence::{AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord};
use crate::{AiError, AiSessionAction, AiSessionTitleWorkClaim, AiSessionTitleWorkInput};

impl OrmAiSessionTitleWorkService {
    pub(super) async fn open_first_message_impl(
        &self,
        claim: &AiSessionTitleWorkClaim,
    ) -> Result<AiSessionTitleWorkInput, AiError> {
        let now = canonical_second(self.clock.now());
        self.current_claim_record(claim, now).await?;
        let first = self.resolve_current(&claim.principal_reference).await?;
        let session = self
            .load_owned_session(first.principal(), claim.session_id, AiSessionAction::Read)
            .await?;
        if !matches!(session.state.as_str(), "active" | "archived")
            || session.title_source != "default"
            || session.title_revision != claim.expected_title_revision
        {
            return Err(AiError::Conflict);
        }
        let message = AiMessageRecord::find_by_id(&self.database, &claim.input_message_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if message.session_id != session.id
            || message.sequence != 1
            || message.message_role != "user"
            || message.content_purged_at.is_some()
            || !(1..=crate::entity_references::MAXIMUM_USER_MESSAGE_BLOCKS)
                .contains(&message.block_count)
            || message.completion_state != "complete"
        {
            return Err(AiError::PersistenceFailed);
        }
        let message_id = message.id;
        let active_claim = claim.clone();
        let block = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    // Re-check the claim and the store's live epoch in the
                    // same transaction that reads the protected block, before
                    // any plaintext reaches the host generator.
                    load_active_claim(tx, &active_claim, now).await?;
                    tx.query::<AiMessageBlockRecord>()
                        .filter(AiMessageBlockRecordWhereInput {
                            message_id: Some(UuidFilter {
                                eq: Some(message_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(crate::entity_references::MAXIMUM_USER_MESSAGE_BLOCKS + 1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        // The title is generated from the text alone; reference blocks that
        // follow it are never shown to the title generator.
        let stored_blocks = block;
        let block = match crate::entity_references::user_message_text_block(
            &stored_blocks,
            message.block_count,
        ) {
            Some(text)
                if stored_blocks
                    .iter()
                    .all(|stored| stored.message_id == message.id) =>
            {
                [text.clone()]
            }
            _ => return Err(AiError::PersistenceFailed),
        };
        let scope = record_scope(&session);
        let policy = self.protection_policy(first.principal(), &scope).await?;
        let opened = self
            .open_value(
                &policy,
                content_context(
                    "graphql_orm_ai_message_blocks",
                    block[0].id,
                    "protected_content",
                    &scope,
                ),
                &block[0].protected_content,
            )
            .await?;
        let object = opened.as_object().ok_or(AiError::PersistenceFailed)?;
        let text = object
            .get("text")
            .and_then(serde_json::Value::as_str)
            .filter(|text| {
                object.len() == 1
                    && !text.trim().is_empty()
                    && text.len() <= self.limits.maximum_message_bytes
            })
            .ok_or(AiError::PersistenceFailed)?
            .to_owned();
        if i64::try_from(text.len()).ok() != Some(block[0].byte_count)
            || i64::try_from(text.lines().count().max(1)).ok() != Some(block[0].line_count)
        {
            return Err(AiError::PersistenceFailed);
        }

        let second = self.resolve_current(&claim.principal_reference).await?;
        if first.reference() != second.reference() {
            return Err(AiError::ReauthorizationFailed);
        }
        let current = self
            .load_owned_session(second.principal(), claim.session_id, AiSessionAction::Read)
            .await?;
        if current.owner_principal_kind != session.owner_principal_kind
            || current.owner_subject != session.owner_subject
            || current.scope_kind != session.scope_kind
            || current.scope_id != session.scope_id
            || current.tenant_id != session.tenant_id
            || current.deleted_at.is_some()
            || !matches!(current.state.as_str(), "active" | "archived")
            || current.title_source != "default"
            || current.title_revision != claim.expected_title_revision
        {
            return Err(AiError::Conflict);
        }
        let current_policy = self.protection_policy(second.principal(), &scope).await?;
        if current_policy != policy {
            return Err(AiError::ReauthorizationFailed);
        }
        let message_id = message.id;
        let message_row_version = message.row_version;
        let message_block_count = message.block_count;
        let block_id = block[0].id;
        let protected_content = block[0].protected_content.clone();
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let current_message = tx
                        .find_by_id::<AiMessageRecord>(&message_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let current_block = tx
                        .find_by_id::<AiMessageBlockRecord>(&block_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_message.row_version != message_row_version
                        || current_message.content_purged_at.is_some()
                        || current_message.block_count != message_block_count
                        || current_block.message_id != message_id
                        || current_block.protected_content != protected_content
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)?;
        self.current_claim_record(claim, canonical_second(self.clock.now()))
            .await?;
        Ok(AiSessionTitleWorkInput::new(
            claim.session_id,
            text,
            current
                .execution_selection
                .as_deref()
                .map(crate::AiSessionExecutionSelection::decode)
                .transpose()?,
        ))
    }
}
