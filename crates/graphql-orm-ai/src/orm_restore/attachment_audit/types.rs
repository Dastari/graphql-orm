//! Audit sentinel, outcome, and evidence types for restored attachment metadata.

use super::super::limits::AiRestoreAttachmentMetadataAuditLimits;
use crate::AiRestoreAuditStatus;

pub(in super::super) const ORM_BACKUP_REDACTED_VALUE: &str = "[graphql-orm:redacted]";

#[derive(serde::Serialize)]
pub(in super::super) struct AttachmentMetadataAuditEvidence {
    pub(super) limits: AttachmentMetadataLimitEvidence,
    pub(super) attachment_rows_digest: Option<String>,
    pub(super) artifact_rows_digest: Option<String>,
    pub(super) session_parent_rows_digest: Option<String>,
    pub(super) message_parent_rows_digest: Option<String>,
    pub(super) expected_object_rows_digest: Option<String>,
}

#[derive(serde::Serialize)]
pub(super) struct AttachmentMetadataLimitEvidence {
    maximum_attachment_bytes: u64,
    maximum_filename_bytes: usize,
    upload_ticket_ttl_seconds: i64,
    upload_processing_ttl_seconds: i64,
    maximum_attachments: usize,
    maximum_artifacts: usize,
}

pub(in super::super) struct AttachmentMetadataAuditOutcome {
    pub(in super::super) status: AiRestoreAuditStatus,
    pub(in super::super) invalid_count: u64,
    pub(in super::super) evidence: AttachmentMetadataAuditEvidence,
}

impl From<AiRestoreAttachmentMetadataAuditLimits> for AttachmentMetadataLimitEvidence {
    fn from(value: AiRestoreAttachmentMetadataAuditLimits) -> Self {
        Self {
            maximum_attachment_bytes: value.service().maximum_attachment_bytes(),
            maximum_filename_bytes: value.service().maximum_filename_bytes(),
            upload_ticket_ttl_seconds: value.service().upload_ticket_ttl().whole_seconds(),
            upload_processing_ttl_seconds: value.service().upload_processing_ttl().whole_seconds(),
            maximum_attachments: value.maximum_attachments(),
            maximum_artifacts: value.maximum_artifacts(),
        }
    }
}
