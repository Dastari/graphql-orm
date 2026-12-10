//! Bounded attachment metadata graph and parent row queries for restore collection.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{MutationContext, OrderDirection};

use super::super::facts::CollectedAttachmentMetadataRows;
use super::super::limits::AiRestoreAttachmentMetadataAuditLimits;
use super::super::support::{RestoreRowBudget, collect_attachment_parents, collect_rows};
use crate::AiOrmBackend;
use crate::persistence::{
    AiAttachmentArtifactRecord, AiAttachmentArtifactRecordOrderByInput, AiAttachmentRecord,
    AiAttachmentRecordOrderByInput, AiMessageRecord, AiMessageRecordWhereInput, AiSessionRecord,
    AiSessionRecordWhereInput,
};

pub(super) async fn collect_attachment_metadata_rows<'tx>(
    tx: &mut MutationContext<'tx, AiOrmBackend>,
    row_budget: &mut RestoreRowBudget,
    attachment_limits: AiRestoreAttachmentMetadataAuditLimits,
) -> Result<CollectedAttachmentMetadataRows, OrmPublicError> {
    let attachment_rows = collect_rows(
        tx,
        row_budget,
        attachment_limits.maximum_attachments(),
        |tx| {
            tx.query::<AiAttachmentRecord>()
                .order_by(AiAttachmentRecordOrderByInput {
                    created_at: Some(OrderDirection::Asc),
                })
        },
    )
    .await?;
    let artifact_rows = collect_rows(
        tx,
        row_budget,
        attachment_limits.maximum_artifacts(),
        |tx| {
            tx.query::<AiAttachmentArtifactRecord>().order_by(
                AiAttachmentArtifactRecordOrderByInput {
                    created_at: Some(OrderDirection::Asc),
                },
            )
        },
    )
    .await?;
    let mut sessions = BTreeMap::new();
    let mut messages = BTreeMap::new();
    if attachment_rows.len() <= attachment_limits.maximum_attachments()
        && artifact_rows.len() <= attachment_limits.maximum_artifacts()
    {
        let session_ids = attachment_rows
            .iter()
            .map(|attachment| attachment.session_id)
            .collect::<BTreeSet<_>>();
        let message_ids = attachment_rows
            .iter()
            .filter_map(|attachment| attachment.message_id)
            .collect::<BTreeSet<_>>();
        sessions = collect_attachment_parents(
            tx,
            row_budget,
            session_ids,
            |tx, id| {
                tx.query::<AiSessionRecord>()
                    .filter(AiSessionRecordWhereInput {
                        id: Some(id),
                        ..Default::default()
                    })
            },
            |row| row.id,
        )
        .await?;
        messages = collect_attachment_parents(
            tx,
            row_budget,
            message_ids,
            |tx, id| {
                tx.query::<AiMessageRecord>()
                    .filter(AiMessageRecordWhereInput {
                        id: Some(id),
                        ..Default::default()
                    })
            },
            |row| row.id,
        )
        .await?;
    }
    Ok(CollectedAttachmentMetadataRows {
        limits: attachment_limits,
        attachments: attachment_rows,
        artifacts: artifact_rows,
        sessions,
        messages,
    })
}
