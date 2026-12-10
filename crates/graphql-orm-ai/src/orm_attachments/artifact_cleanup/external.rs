//! External local-blob and fenced provider-file deletion for claimed artifacts.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiAttachmentService;
use crate::orm_support::map_transaction;
use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput,
    UpdateAiAttachmentArtifactRecordInput,
};
use crate::{AiError, AiProviderFileDeletionRequest, ProviderKind, valid_safe_reference};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum ArtifactCleanupOutcome {
    Absent,
    LocalUnconfirmed,
    ProviderUnconfirmed,
}

impl OrmAiAttachmentService {
    pub(in super::super) async fn cleanup_artifact_external_objects(
        &self,
        claimed: &mut AiAttachmentArtifactRecord,
        now: i64,
    ) -> Result<ArtifactCleanupOutcome, AiError> {
        if let Some(reference) = claimed.blob_reference.as_deref()
            && !self.delete_blob_if_present(reference).await
        {
            return Ok(ArtifactCleanupOutcome::LocalUnconfirmed);
        }
        let Some(reference) = claimed.provider_reference.clone() else {
            return Ok(ArtifactCleanupOutcome::Absent);
        };
        if claimed.provider_delete_attempts.unwrap_or(0)
            >= i64::from(self.cleanup_limits.maximum_provider_delete_attempts)
        {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        }
        let Some(service) = &self.provider_file_deletion else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let Some(provider_kind) = claimed
            .provider_kind
            .as_deref()
            .and_then(parse_provider_kind)
        else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let Some(profile) = claimed
            .provider_profile_id
            .clone()
            .filter(|id| valid_safe_reference(id, 200))
        else {
            return Ok(ArtifactCleanupOutcome::ProviderUnconfirmed);
        };
        let previous = claimed.provider_delete_requested_at.is_some();
        let attempts = claimed
            .provider_delete_attempts
            .unwrap_or(0)
            .checked_add(1)
            .ok_or(AiError::PersistenceFailed)?;
        let id = claimed.id;
        let version = claimed.row_version;
        // Commit intent before the network call. Never send from a stale cleanup fence.
        let updated = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    tx.compare_and_swap::<AiAttachmentArtifactRecord>(
                        &id,
                        version,
                        AiAttachmentArtifactRecordWhereInput {
                            cleanup_state: Some(StringFilter {
                                eq: Some(
                                    AttachmentArtifactCleanupState::CleanupInProgress
                                        .as_str()
                                        .to_owned(),
                                ),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        UpdateAiAttachmentArtifactRecordInput {
                            provider_delete_requested_at: Some(Some(now)),
                            provider_delete_attempts: Some(Some(attempts)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        *claimed = match updated {
            ConditionalUpdateOutcome::Updated(row) => row,
            _ => return Err(AiError::Conflict),
        };
        let request = AiProviderFileDeletionRequest::new(
            claimed.id,
            claimed.attachment_id,
            claimed.artifact_kind.clone(),
            provider_kind,
            profile,
            reference,
        )
        .with_cleanup_evidence(previous, claimed.provider_expires_at, now);
        Ok(
            if service.delete_and_confirm_absent(&request).await.is_ok() {
                ArtifactCleanupOutcome::Absent
            } else {
                ArtifactCleanupOutcome::ProviderUnconfirmed
            },
        )
    }
}

fn parse_provider_kind(value: &str) -> Option<ProviderKind> {
    match value {
        "openai" => Some(ProviderKind::OpenAi),
        "anthropic" => Some(ProviderKind::Anthropic),
        "xai" => Some(ProviderKind::Xai),
        "ollama" => Some(ProviderKind::Ollama),
        "openai_compatible" => Some(ProviderKind::OpenAiCompatible),
        "local_harness" => Some(ProviderKind::LocalHarness),
        "chat_completions" => Some(ProviderKind::ChatCompletions),
        _ => None,
    }
}
