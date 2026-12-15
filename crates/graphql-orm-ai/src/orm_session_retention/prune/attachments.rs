use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::support::{bounded_retention_rows, delete_ids_exact};
use super::super::validation::{
    attachment_artifact_cleanup_pending, attachment_artifact_ready_for_metadata_delete,
    attachment_cleanup_pending, attachment_ready_for_metadata_delete, validate_attachment,
    validate_attachment_artifact,
};
use super::context::PruneLimits;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::{
    AttachmentArtifactCleanupState, AttachmentProcessingState, AttachmentQuarantineState,
};
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput, AiAttachmentRecord,
    AiAttachmentRecordWhereInput, UpdateAiAttachmentArtifactRecordInput,
    UpdateAiAttachmentRecordInput,
};

#[derive(Default)]
pub(super) struct AttachmentCleanupOutcome {
    pub(super) attachment_cleanups_requested: usize,
    pub(super) attachments_deleted: usize,
    pub(super) attachment_artifact_cleanups_requested: usize,
    pub(super) attachment_artifacts_deleted: usize,
    pub(super) attachment_cleanup_blocked: bool,
}

pub(super) async fn cleanup_session_attachments(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    limits: &PruneLimits,
    filtering_excluded: bool,
) -> Result<AttachmentCleanupOutcome, OrmPublicError> {
    let mut outcome = AttachmentCleanupOutcome::default();
    let maximum_attachments = usize::try_from(limits.attachment_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let attachments = bounded_retention_rows!(
        tx,
        AiAttachmentRecord,
        AiAttachmentRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_attachments,
        limits.retention_query_page_size
    );
    if attachments.overflowed {
        outcome.attachment_cleanup_blocked = true;
        return Ok(outcome);
    }
    // Never request cleanup or delete an attachment row while row filtering
    // cannot be excluded: `AiAttachmentArtifactRecord` links only by
    // `attachment_id`, so deleting the parent while an artifact is hidden
    // would orphan protected artifact content (#1568).
    if !filtering_excluded {
        if !attachments.rows.is_empty() {
            outcome.attachment_cleanup_blocked = true;
        }
        return Ok(outcome);
    }
    let mut remaining_artifact_capacity = usize::try_from(limits.attachment_artifact_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut attachments_with_artifacts = Vec::with_capacity(attachments.rows.len());
    for attachment in attachments.rows {
        validate_attachment(&attachment, session_id)?;
        let artifacts = bounded_retention_rows!(
            tx,
            AiAttachmentArtifactRecord,
            AiAttachmentArtifactRecordWhereInput {
                attachment_id: Some(UuidFilter {
                    eq: Some(attachment.id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            remaining_artifact_capacity,
            limits.retention_query_page_size
        );
        if artifacts.overflowed {
            outcome.attachment_cleanup_blocked = true;
            break;
        }
        remaining_artifact_capacity -= artifacts.rows.len();
        for artifact in &artifacts.rows {
            validate_attachment_artifact(artifact, attachment.id)?;
        }
        attachments_with_artifacts.push((attachment, artifacts.rows));
    }
    if !outcome.attachment_cleanup_blocked {
        let mut artifact_ids_to_delete = Vec::new();
        let mut attachment_ids_to_delete = Vec::new();
        for (attachment, artifacts) in attachments_with_artifacts {
            let mut artifact_dependency_remains = false;
            for artifact in artifacts {
                if attachment_artifact_ready_for_metadata_delete(&artifact) {
                    artifact_ids_to_delete.push(artifact.id);
                    outcome.attachment_artifacts_deleted += 1;
                    continue;
                }
                artifact_dependency_remains = true;
                if attachment_artifact_cleanup_pending(&artifact)
                    || artifact.cleanup_state.as_deref() == Some("cleanup_unconfirmed")
                {
                    outcome.attachment_cleanup_blocked = true;
                    continue;
                }
                let updated = tx
                    .compare_and_swap::<AiAttachmentArtifactRecord>(
                        &artifact.id,
                        artifact.row_version,
                        AiAttachmentArtifactRecordWhereInput {
                            attachment_id: Some(UuidFilter {
                                eq: Some(attachment.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        },
                        UpdateAiAttachmentArtifactRecordInput {
                            cleanup_state: Some(Some(
                                AttachmentArtifactCleanupState::CleanupRequired
                                    .as_str()
                                    .to_owned(),
                            )),
                            cleanup_lease_expires_at: Some(None),
                            cleanup_next_attempt_at: Some(None),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                outcome.attachment_artifact_cleanups_requested += 1;
                outcome.attachment_cleanup_blocked = true;
            }
            if artifact_dependency_remains {
                continue;
            }
            if attachment_ready_for_metadata_delete(&attachment) {
                attachment_ids_to_delete.push(attachment.id);
                outcome.attachments_deleted += 1;
                continue;
            }
            if attachment_cleanup_pending(&attachment) {
                outcome.attachment_cleanup_blocked = true;
                continue;
            }
            let updated = tx
                .compare_and_swap::<AiAttachmentRecord>(
                    &attachment.id,
                    attachment.row_version,
                    AiAttachmentRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    UpdateAiAttachmentRecordInput {
                        upload_token_hash: Some(None),
                        upload_expires_at: Some(None),
                        quarantine_state: Some(
                            AttachmentQuarantineState::Deleting.as_str().to_owned(),
                        ),
                        processing_state: Some(
                            AttachmentProcessingState::RetentionCleanupRequired
                                .as_str()
                                .to_owned(),
                        ),
                        processing_expires_at: Some(None),
                        cleanup_lease_expires_at: Some(None),
                        cleanup_next_attempt_at: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
            if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            outcome.attachment_cleanups_requested += 1;
            outcome.attachment_cleanup_blocked = true;
        }
        delete_ids_exact::<AiAttachmentArtifactRecord>(tx, &artifact_ids_to_delete).await?;
        delete_ids_exact::<AiAttachmentRecord>(tx, &attachment_ids_to_delete).await?;
    }
    Ok(outcome)
}
