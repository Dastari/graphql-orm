//! Bounded selection of attachment artifacts eligible for cleanup.

use std::collections::BTreeMap;

use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::super::service::OrmAiAttachmentService;
use super::eligibility::is_artifact_cleanup_eligible;
use crate::AiError;
use crate::orm_support::map_orm;
use crate::persisted_state::AttachmentArtifactCleanupState;
use crate::persistence::{AiAttachmentArtifactRecord, AiAttachmentArtifactRecordWhereInput};

impl OrmAiAttachmentService {
    pub(in super::super) async fn artifact_cleanup_candidates(
        &self,
        now: i64,
    ) -> Result<Vec<AiAttachmentArtifactRecord>, AiError> {
        let limit = i64::from(self.cleanup_limits.maximum_batch_size);
        let queries = [
            AiAttachmentArtifactRecordWhereInput {
                cleanup_state: Some(StringFilter {
                    eq: Some(
                        AttachmentArtifactCleanupState::CleanupRequired
                            .as_str()
                            .to_owned(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
            AiAttachmentArtifactRecordWhereInput {
                cleanup_state: Some(StringFilter {
                    eq: Some(
                        AttachmentArtifactCleanupState::CleanupBackoff
                            .as_str()
                            .to_owned(),
                    ),
                    ..Default::default()
                }),
                ..Default::default()
            },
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
        ];
        let mut candidates = BTreeMap::new();
        for query in queries {
            if candidates.len() >= self.cleanup_limits.maximum_batch_size as usize {
                break;
            }
            let connection = {
                let filter = query;
                crate::orm_read_bounds::keyset_window(
                    self.database.pagination_config().max_limit,
                    KeysetConnectionInput {
                        first: Some(limit),
                        ..Default::default()
                    },
                    move |chunk| {
                        AiAttachmentArtifactRecord::keyset_connection_page(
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
                if is_artifact_cleanup_eligible(&edge.node, now) {
                    candidates.entry(edge.node.id).or_insert(edge.node);
                }
            }
        }
        let mut candidates = candidates.into_values().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| (candidate.created_at, candidate.id));
        candidates.truncate(self.cleanup_limits.maximum_batch_size as usize);
        Ok(candidates)
    }
}
