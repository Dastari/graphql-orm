use std::collections::{BTreeMap, BTreeSet};

use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentRecord, AiMessageRecord, AiSessionRecord,
};
use crate::{AiError, AiRestoreAuditStatus};

use super::attachment_validation::{
    restored_attachment_artifact_is_valid, restored_attachment_is_valid,
};
use super::facts::{audit_status, serialized_digest};
use super::limits::AiRestoreAttachmentMetadataAuditLimits;

pub(super) struct CollectedAttachmentMetadataRows {
    pub(super) limits: AiRestoreAttachmentMetadataAuditLimits,
    pub(super) attachments: Vec<AiAttachmentRecord>,
    pub(super) artifacts: Vec<AiAttachmentArtifactRecord>,
    pub(super) sessions: BTreeMap<graphql_orm::uuid::Uuid, Option<AiSessionRecord>>,
    pub(super) messages: BTreeMap<graphql_orm::uuid::Uuid, Option<AiMessageRecord>>,
}

#[derive(serde::Serialize)]
pub(super) struct AttachmentMetadataAuditEvidence {
    limits: AttachmentMetadataLimitEvidence,
    attachment_rows_digest: Option<String>,
    artifact_rows_digest: Option<String>,
    session_parent_rows_digest: Option<String>,
    message_parent_rows_digest: Option<String>,
    expected_object_rows_digest: Option<String>,
}

#[derive(serde::Serialize)]
struct AttachmentMetadataLimitEvidence {
    maximum_attachment_bytes: u64,
    maximum_filename_bytes: usize,
    upload_ticket_ttl_seconds: i64,
    upload_processing_ttl_seconds: i64,
    maximum_attachments: usize,
    maximum_artifacts: usize,
}

pub(super) struct AttachmentMetadataAuditOutcome {
    pub(super) status: AiRestoreAuditStatus,
    pub(super) invalid_count: u64,
    pub(super) evidence: AttachmentMetadataAuditEvidence,
}

impl CollectedAttachmentMetadataRows {
    pub(super) fn audit(mut self) -> Result<AttachmentMetadataAuditOutcome, AiError> {
        let truncated = self.attachments.len() > self.limits.maximum_attachments()
            || self.artifacts.len() > self.limits.maximum_artifacts();
        if truncated {
            self.attachments.clear();
            self.artifacts.clear();
            self.sessions.clear();
            self.messages.clear();
        }
        self.attachments
            .sort_by_key(|record| (record.created_at, record.id));
        self.artifacts
            .sort_by_key(|record| (record.created_at, record.id));

        let (
            attachment_rows_digest,
            artifact_rows_digest,
            session_parent_rows_digest,
            message_parent_rows_digest,
        ) = if truncated {
            (None, None, None, None)
        } else {
            (
                Some(serialized_digest(&self.attachments)?),
                Some(serialized_digest(&self.artifacts)?),
                Some(serialized_digest(&self.sessions)?),
                Some(serialized_digest(&self.messages)?),
            )
        };

        let mut invalid = BTreeSet::new();
        let mut local_references = BTreeMap::new();
        let mut provider_references = BTreeMap::new();
        let attachment_ids = self
            .attachments
            .iter()
            .map(|record| record.id)
            .collect::<BTreeSet<_>>();
        let non_deleted_attachment_ids = self
            .attachments
            .iter()
            .filter(|record| record.deleted_at.is_none())
            .map(|record| record.id)
            .collect::<BTreeSet<_>>();
        for record in &self.attachments {
            if !restored_attachment_is_valid(
                record,
                &self.sessions,
                &self.messages,
                self.limits.service(),
            ) {
                invalid.insert((false, record.id));
            }
            for reference in [
                record.blob_reference.as_deref(),
                record.quarantine_blob_reference.as_deref(),
            ]
            .into_iter()
            .flatten()
            {
                record_unique_reference(
                    &mut local_references,
                    reference,
                    (false, record.id),
                    &mut invalid,
                );
            }
        }
        for record in &self.artifacts {
            if !attachment_ids.contains(&record.attachment_id)
                || !non_deleted_attachment_ids.contains(&record.attachment_id)
                || invalid.contains(&(false, record.attachment_id))
                || !restored_attachment_artifact_is_valid(record)
            {
                invalid.insert((true, record.id));
            }
            if let Some(reference) = record.blob_reference.as_deref() {
                record_unique_reference(
                    &mut local_references,
                    reference,
                    (true, record.id),
                    &mut invalid,
                );
            }
            if let (Some(kind), Some(profile), Some(reference)) = (
                record.provider_kind.as_deref(),
                record.provider_profile_id.as_deref(),
                record.provider_reference.as_deref(),
            ) {
                let exact_reference = (kind.to_owned(), profile.to_owned(), reference.to_owned());
                if let Some(existing) = provider_references.insert(exact_reference, record.id) {
                    invalid.insert((true, existing));
                    invalid.insert((true, record.id));
                }
            }
        }

        let expected_objects = self
            .attachments
            .iter()
            .flat_map(|record| {
                [
                    record.blob_reference.as_ref().map(|reference| {
                        (
                            "attachment",
                            record.id,
                            reference,
                            record.byte_count,
                            record.sha256.as_deref(),
                            record.detected_mime.as_deref(),
                        )
                    }),
                    record.quarantine_blob_reference.as_ref().map(|reference| {
                        (
                            "attachment_quarantine",
                            record.id,
                            reference,
                            record.byte_count,
                            record.sha256.as_deref(),
                            record.detected_mime.as_deref(),
                        )
                    }),
                ]
                .into_iter()
                .flatten()
            })
            .chain(self.artifacts.iter().filter_map(|record| {
                record.blob_reference.as_ref().map(|reference| {
                    (
                        "attachment_artifact",
                        record.id,
                        reference,
                        Some(record.byte_count),
                        record.sha256.as_deref(),
                        record.detected_mime.as_deref(),
                    )
                })
            }))
            .collect::<Vec<_>>();
        let expected_object_rows_digest = if truncated {
            None
        } else {
            Some(serialized_digest(&expected_objects)?)
        };
        let invalid_count = invalid.len() as u64;

        Ok(AttachmentMetadataAuditOutcome {
            status: audit_status(truncated, invalid_count),
            invalid_count,
            evidence: AttachmentMetadataAuditEvidence {
                limits: AttachmentMetadataLimitEvidence::from(self.limits),
                attachment_rows_digest,
                artifact_rows_digest,
                session_parent_rows_digest,
                message_parent_rows_digest,
                expected_object_rows_digest,
            },
        })
    }
}

impl From<AiRestoreAttachmentMetadataAuditLimits> for AttachmentMetadataLimitEvidence {
    fn from(value: AiRestoreAttachmentMetadataAuditLimits) -> Self {
        let service = value.service();
        Self {
            maximum_attachment_bytes: service.maximum_attachment_bytes(),
            maximum_filename_bytes: service.maximum_filename_bytes(),
            upload_ticket_ttl_seconds: service.upload_ticket_ttl().whole_seconds(),
            upload_processing_ttl_seconds: service.upload_processing_ttl().whole_seconds(),
            maximum_attachments: value.maximum_attachments(),
            maximum_artifacts: value.maximum_artifacts(),
        }
    }
}

fn record_unique_reference(
    references: &mut BTreeMap<String, (bool, uuid::Uuid)>,
    reference: &str,
    row: (bool, uuid::Uuid),
    invalid: &mut BTreeSet<(bool, uuid::Uuid)>,
) {
    if let Some(existing) = references.insert(reference.to_owned(), row) {
        invalid.insert(existing);
        invalid.insert(row);
    }
}
