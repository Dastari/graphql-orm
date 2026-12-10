use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::super::support::SessionCandidatePage;
use super::super::validation::validate_cursor;
use super::OrmAiSessionRetentionService;
use crate::AiError;
use crate::orm_support::map_orm;
use crate::persistence::{AiSessionRecord, AiSessionRecordWhereInput};

impl OrmAiSessionRetentionService {
    pub(super) async fn candidates(
        &self,
        after: Option<String>,
    ) -> Result<SessionCandidatePage, AiError> {
        validate_cursor(after.as_deref())?;
        let connection = {
            let filter = AiSessionRecordWhereInput {
                state: Some(StringFilter {
                    in_list: Some(vec![
                        "active".to_owned(),
                        "archived".to_owned(),
                        "deleting".to_owned(),
                    ]),
                    ..Default::default()
                }),
                ..Default::default()
            };
            crate::orm_read_bounds::keyset_window(
                self.database.pagination_config().max_limit,
                KeysetConnectionInput {
                    after,
                    // Exactly `maximum_sessions` per pass: `keyset_window` reads
                    // them in pages within the database maximum.
                    first: Some(i64::try_from(self.limits.maximum_sessions).map_err(|_| {
                        AiError::InvalidConfiguration("invalid scan limit".to_owned())
                    })?),
                    ..Default::default()
                },
                move |chunk| {
                    AiSessionRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
                },
            )
        }
        .await
        .map_err(map_orm)?;
        let next_cursor = connection
            .page_info
            .has_next_page
            .then_some(connection.page_info.end_cursor)
            .flatten();
        Ok(SessionCandidatePage {
            sessions: connection.edges.into_iter().map(|edge| edge.node).collect(),
            next_cursor,
        })
    }
}
