//! Retained session source lookup and current user prompt text loading.

use uuid::Uuid;

use crate::persistence::{
    AiMessageBlockRecord, AiMessageBlockRecordWhereInput, AiMessageRecord,
    AiToolResultSourceRecord, AiToolResultSourceRecordWhereInput,
};
use crate::{
    AiEgressManifest, AiError, AiRunLease, AiScope, AiToolCallId, AiToolResultDisclosureContext,
    AiToolResultDisclosurePurpose,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{classification_value, protection_context};

impl OrmAiApplicationToolCallService {
    pub(crate) async fn retained_session_sources(
        &self,
        lease: &AiRunLease,
        inference: &AiEgressManifest,
        binding_id: Uuid,
        cursor_fingerprint: &str,
    ) -> Result<Vec<AiToolResultDisclosureContext>, AiError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            Box::pin(self.retained_session_sources_inner(
                lease,
                inference,
                binding_id,
                cursor_fingerprint,
            )),
        )
        .await
        .map_err(|_| AiError::ToolExecutionFailed)?
    }

    async fn retained_session_sources_inner(
        &self,
        lease: &AiRunLease,
        inference: &AiEgressManifest,
        binding_id: Uuid,
        cursor_fingerprint: &str,
    ) -> Result<Vec<AiToolResultDisclosureContext>, AiError> {
        use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
        self.current_access(lease, &inference.scope).await?;
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        // Query only small source-address rows. Never scan entire protected result/argument bodies
        // to discover history. An incomplete bounded source list cannot admit a retained cursor.
        let rows = AiToolResultSourceRecord::query(self.run_service.custody_database().pool())
            .filter(AiToolResultSourceRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(lease.session_id().0),
                    ..Default::default()
                }),
                provider_kind: Some(StringFilter {
                    eq: Some(inference.provider_kind.clone()),
                    ..Default::default()
                }),
                provider_profile_id: Some(StringFilter {
                    eq: Some(inference.provider_profile_id.clone()),
                    ..Default::default()
                }),
                provider_model: Some(StringFilter {
                    eq: Some(inference.model.clone()),
                    ..Default::default()
                }),
                provider_session_binding_id: Some(UuidFilter {
                    eq: Some(binding_id),
                    ..Default::default()
                }),
                provider_cursor_fingerprint: Some(StringFilter {
                    eq: Some(cursor_fingerprint.to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(65)
            .fetch_all()
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
        if rows.len() > 64 {
            return Err(AiError::ResultBudgetExceeded);
        }
        let operation = async {
            let mut sources = Vec::with_capacity(rows.len());
            for row in rows {
                let source = self
                    .reopen_tool_result_source(
                        lease,
                        AiToolCallId(row.id),
                        AiToolResultDisclosurePurpose::History,
                    )
                    .await?;
                if source.source_reference() != row.source_reference
                    || source.execution_provenance().run_id().0 != row.run_id
                    || source.execution_provenance().provider_kind().as_str() != row.provider_kind
                    || source.execution_provenance().provider_profile_id()
                        != row.provider_profile_id
                    || source.execution_provenance().provider_model() != row.provider_model
                    || classification_value(source.classification()) != row.classification
                    || i64::try_from(source.images().len()).ok() != Some(row.image_count)
                {
                    return Err(AiError::Conflict);
                }
                sources.push(source);
            }
            self.run_service
                .validate_tool_disclosure_fence(lease)
                .await?;
            Ok(sources)
        };
        tokio::time::timeout(std::time::Duration::from_secs(30), Box::pin(operation))
            .await
            .map_err(|_| AiError::ToolExecutionFailed)?
    }

    pub(crate) async fn current_user_text(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<String, AiError> {
        use graphql_orm::graphql::filters::UuidFilter;
        crate::orm_support::heap_future(|| self.run_service.validate_tool_disclosure_fence(lease))
            .await?;
        let principal =
            crate::orm_support::heap_future(|| self.current_access(lease, scope)).await?;
        let policy = crate::orm_support::heap_future(|| {
            self.runtime
                .content_protection_policy_resolver()
                .resolve(principal.principal(), scope)
        })
        .await?;
        let message = AiMessageRecord::find_by_id(
            self.run_service.custody_database(),
            &lease.input_message_id(),
        )
        .await
        .map_err(|_| AiError::PersistenceFailed)?
        .ok_or(AiError::NotFound)?;
        if message.session_id != lease.session_id().0
            || message.run_id != Some(lease.run_id().0)
            || message.message_role != "user"
            || message.content_purged_at.is_some()
            || message.completion_state != "complete"
            || !(1..=crate::entity_references::MAXIMUM_USER_MESSAGE_BLOCKS)
                .contains(&message.block_count)
            || message.author_subject.as_deref()
                != Some(lease.principal_reference().subject.as_str())
            || !policy.ready
            || policy.scope != *scope
        {
            return Err(AiError::Conflict);
        }
        let blocks = AiMessageBlockRecord::query(self.run_service.custody_database().pool())
            .filter(AiMessageBlockRecordWhereInput {
                message_id: Some(UuidFilter {
                    eq: Some(message.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(crate::entity_references::MAXIMUM_USER_MESSAGE_BLOCKS + 1)
            .fetch_all()
            .await
            .map_err(|_| AiError::PersistenceFailed)?;
        // Only the text is the user's instruction. Reference blocks that
        // follow it are server-resolved data and are not returned here.
        let Some(block) =
            crate::entity_references::user_message_text_block(&blocks, message.block_count)
        else {
            return Err(AiError::Conflict);
        };
        if block.message_id != message.id
            || block.byte_count < 0
            || usize::try_from(block.byte_count)
                .map_or(true, |bytes| bytes > self.limits.maximum_model_output_bytes)
        {
            return Err(AiError::Conflict);
        }
        let value = crate::orm_support::heap_future(|| {
            self.open(
                &policy,
                protection_context(
                    "graphql_orm_ai_message_blocks",
                    block.id,
                    "protected_content",
                    scope,
                ),
                &block.protected_content,
            )
        })
        .await?;
        let text = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .ok_or(AiError::Conflict)?;
        if i64::try_from(text.len()).ok() != Some(block.byte_count) {
            return Err(AiError::Conflict);
        }
        crate::orm_support::heap_future(|| self.run_service.validate_tool_disclosure_fence(lease))
            .await?;
        Ok(text.to_owned())
    }
}
