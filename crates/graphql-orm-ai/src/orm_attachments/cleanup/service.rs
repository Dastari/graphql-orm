use async_trait::async_trait;

use super::super::artifact_cleanup::ArtifactCleanupOutcome;
use super::super::service::OrmAiAttachmentService;
use crate::{AiAttachmentCleanupReport, AiAttachmentCleanupService, AiError};

impl OrmAiAttachmentService {
    pub(in crate::orm_attachments) async fn delete_blob_if_present(&self, reference: &str) -> bool {
        match self.blob_store.blob_exists(reference).await {
            Ok(false) => true,
            Ok(true) => match self.blob_store.delete_blob(reference).await {
                Ok(()) => self
                    .blob_store
                    .blob_exists(reference)
                    .await
                    .is_ok_and(|exists| !exists),
                Err(_) => self
                    .blob_store
                    .blob_exists(reference)
                    .await
                    .is_ok_and(|exists| !exists),
            },
            Err(_) => false,
        }
    }
}

#[async_trait]
impl AiAttachmentCleanupService for OrmAiAttachmentService {
    async fn cleanup_once(&self) -> Result<AiAttachmentCleanupReport, AiError> {
        let now = self.clock.now().unix_timestamp();
        let artifact_candidates = self.artifact_cleanup_candidates(now).await?;
        let mut report = AiAttachmentCleanupReport {
            artifacts_examined: u32::try_from(artifact_candidates.len()).unwrap_or(u32::MAX),
            ..Default::default()
        };
        for candidate in artifact_candidates {
            let Some(mut claimed) = self.claim_artifact_cleanup(&candidate, now).await? else {
                report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
                continue;
            };
            let external = match self
                .cleanup_artifact_external_objects(&mut claimed, now)
                .await
            {
                Ok(outcome) => outcome,
                Err(AiError::Conflict) => {
                    report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let terminal = external == ArtifactCleanupOutcome::ProviderUnconfirmed
                && claimed.provider_delete_attempts.unwrap_or(0)
                    >= i64::from(self.cleanup_limits.maximum_provider_delete_attempts);
            if !self
                .finish_artifact_cleanup(&claimed, external, now)
                .await?
            {
                report.artifacts_deferred = report.artifacts_deferred.saturating_add(1);
            } else if external == ArtifactCleanupOutcome::Absent {
                report.artifacts_cleaned = report.artifacts_cleaned.saturating_add(1);
            } else if terminal {
                tracing::warn!(
                    code = "provider_cleanup_attempts_exhausted",
                    outcome = "cleanup_unconfirmed",
                    "provider artifact absence remains unconfirmed"
                );
                report.artifacts_unconfirmed = report.artifacts_unconfirmed.saturating_add(1);
            } else {
                report.artifacts_failed = report.artifacts_failed.saturating_add(1);
            }
        }
        let remaining = self
            .cleanup_limits
            .maximum_batch_size
            .saturating_sub(report.artifacts_examined);
        if remaining == 0 {
            return Ok(report);
        }
        let candidates = self.cleanup_candidates(now, remaining).await?;
        report.examined = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
        for candidate in candidates {
            let Some(claimed) = self.claim_cleanup(&candidate, now).await? else {
                report.deferred = report.deferred.saturating_add(1);
                continue;
            };
            let mut storage_deleted = true;
            for reference in [
                claimed.blob_reference.as_deref(),
                claimed.quarantine_blob_reference.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                storage_deleted &= self.delete_blob_if_present(reference).await;
            }
            if !self.finish_cleanup(&claimed, storage_deleted, now).await? {
                report.deferred = report.deferred.saturating_add(1);
            } else if storage_deleted {
                report.cleaned = report.cleaned.saturating_add(1);
            } else {
                report.failed = report.failed.saturating_add(1);
            }
        }
        Ok(report)
    }
}
