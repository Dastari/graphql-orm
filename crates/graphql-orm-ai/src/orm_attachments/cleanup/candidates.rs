use std::collections::BTreeMap;

use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::super::service::OrmAiAttachmentService;
use super::eligibility::is_cleanup_eligible;
use crate::AiError;
use crate::orm_support::map_orm;
use crate::persisted_state::{AttachmentProcessingState, AttachmentQuarantineState};
use crate::persistence::{AiAttachmentRecord, AiAttachmentRecordWhereInput};

impl OrmAiAttachmentService {
    pub(super) async fn cleanup_candidates(
        &self,
        now: i64,
        maximum_batch_size: u32,
    ) -> Result<Vec<AiAttachmentRecord>, AiError> {
        let limit = i64::from(maximum_batch_size);
        let queries = [
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::PendingUpload.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::Uploading.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                quarantine_state: Some(StringFilter {
                    eq: Some(AttachmentQuarantineState::Deleting.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentRecordWhereInput {
                processing_state: Some(StringFilter {
                    in_list: Some(vec![
                        AttachmentProcessingState::CleanupRequired
                            .as_str()
                            .to_owned(),
                        AttachmentProcessingState::CleanupBackoff
                            .as_str()
                            .to_owned(),
                        AttachmentProcessingState::CleanupInProgress
                            .as_str()
                            .to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            },
        ];
        let mut candidates = BTreeMap::new();
        for query in queries {
            if candidates.len() >= maximum_batch_size as usize {
                break;
            }
            let connection = {
                let filter = query;
                crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    KeysetConnectionInput {
                        last: Some(limit),
                        ..Default::default()
                    },
                    move |chunk| {
                        AiAttachmentRecord::keyset_connection_page(
                            &self.database,
                            filter.clone(),
                            chunk,
                        )
                    },
                )
            }
            .await
            .map_err(map_orm)?;
            for edge in connection.edges {
                if is_cleanup_eligible(&edge.node, now) {
                    candidates.entry(edge.node.id).or_insert(edge.node);
                }
            }
        }
        let mut candidates = candidates.into_values().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| (candidate.created_at, candidate.id));
        candidates.truncate(maximum_batch_size as usize);
        Ok(candidates)
    }
}
