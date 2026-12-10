//! Bounded session and triage candidate scans for triage list queries.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::super::service::OrmAiSessionTriageService;
use super::MAXIMUM_BATCH_SESSION_IDS;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction};
use crate::persistence::{
    AiSessionRecord, AiSessionRecordWhereInput, AiSessionTriageRecord,
    AiSessionTriageRecordWhereInput,
};

impl OrmAiSessionTriageService {
    pub(super) async fn load_owned_sessions_bounded(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        states: Vec<String>,
    ) -> Result<(Vec<AiSessionRecord>, bool), AiError> {
        let max_scan = i64::try_from(self.limits.maximum_list_scan_sessions())
            .map_err(|_| AiError::PersistenceFailed)?;
        let filter = AiSessionRecordWhereInput {
            owner_principal_kind: Some(StringFilter {
                eq: Some(principal_kind.to_owned()),
                ..Default::default()
            }),
            owner_subject: Some(StringFilter {
                eq: Some(principal_subject.to_owned()),
                ..Default::default()
            }),
            state: Some(StringFilter {
                in_list: Some(states),
                ..Default::default()
            }),
            ..Default::default()
        };
        let connection = crate::orm_read_bounds::keyset_window(
            self.database.pagination_config().max_limit,
            KeysetConnectionInput {
                first: Some(max_scan),
                ..Default::default()
            },
            move |chunk| {
                AiSessionRecord::keyset_connection_page(&self.database, filter.clone(), chunk)
            },
        )
        .await
        .map_err(map_orm)?;
        let mut seen = BTreeSet::new();
        let mut rows = Vec::with_capacity(connection.edges.len());
        for edge in connection.edges {
            let row = edge.node;
            if row.owner_principal_kind != principal_kind || row.owner_subject != principal_subject
            {
                return Err(AiError::PersistenceFailed);
            }
            if seen.insert(row.id) && row.deleted_at.is_none() {
                rows.push(row);
            }
        }
        Ok((rows, connection.page_info.has_next_page))
    }

    pub(super) async fn load_principal_triage_rows_bounded(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        mut filter: AiSessionTriageRecordWhereInput,
    ) -> Result<(Vec<AiSessionTriageRecord>, bool), AiError> {
        let max_scan = self.limits.maximum_list_scan_sessions();
        let query_limit =
            i64::try_from(max_scan.saturating_add(1)).map_err(|_| AiError::PersistenceFailed)?;
        filter.principal_kind = Some(StringFilter {
            eq: Some(principal_kind.to_owned()),
            ..Default::default()
        });
        filter.principal_subject = Some(StringFilter {
            eq: Some(principal_subject.to_owned()),
            ..Default::default()
        });
        let mut rows = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    tx.query::<AiSessionTriageRecord>()
                        .filter(filter)
                        .default_order()
                        .internal_limit(query_limit)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .map_err(map_transaction)?;
        let truncated = rows.len() > max_scan;
        if truncated {
            rows.truncate(max_scan);
        }
        for row in &rows {
            if row.principal_kind != principal_kind || row.principal_subject != principal_subject {
                return Err(AiError::PersistenceFailed);
            }
        }
        Ok((rows, truncated))
    }

    pub(super) async fn load_owned_sessions_by_ids(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        states: &[String],
        session_ids: &[Uuid],
    ) -> Result<Vec<AiSessionRecord>, AiError> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(MAXIMUM_BATCH_SESSION_IDS) {
            let chunk_ids = chunk.to_vec();
            let kind = principal_kind.to_owned();
            let subject = principal_subject.to_owned();
            let states_vec = states.to_vec();
            let chunk_limit =
                i64::try_from(chunk_ids.len()).map_err(|_| AiError::PersistenceFailed)?;
            let page = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        tx.query::<AiSessionRecord>()
                            .filter(AiSessionRecordWhereInput {
                                id: Some(UuidFilter {
                                    in_list: Some(chunk_ids),
                                    ..Default::default()
                                }),
                                owner_principal_kind: Some(StringFilter {
                                    eq: Some(kind),
                                    ..Default::default()
                                }),
                                owner_subject: Some(StringFilter {
                                    eq: Some(subject),
                                    ..Default::default()
                                }),
                                state: Some(StringFilter {
                                    in_list: Some(states_vec),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)
                    })
                })
                .await
                .map_err(map_transaction)?;
            for row in page {
                if row.owner_principal_kind != principal_kind
                    || row.owner_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                if row.deleted_at.is_none() {
                    sessions.push(row);
                }
            }
        }
        Ok(sessions)
    }
}
