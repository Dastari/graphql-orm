//! Chunked per-principal triage and visit map hydration for session batches and listings.

use std::collections::BTreeMap;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::super::service::OrmAiSessionTriageService;
use super::MAXIMUM_BATCH_SESSION_IDS;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSessionTriageRecord, AiSessionTriageRecordWhereInput, AiSessionVisitRecord,
    AiSessionVisitRecordWhereInput,
};

impl OrmAiSessionTriageService {
    pub(super) async fn load_triage_and_visit_maps(
        &self,
        principal_kind: &str,
        principal_subject: &str,
        session_ids: &[Uuid],
    ) -> Result<
        (
            BTreeMap<Uuid, AiSessionTriageRecord>,
            BTreeMap<Uuid, AiSessionVisitRecord>,
        ),
        AiError,
    > {
        if session_ids.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new()));
        }
        let chunk_size = self.database.pagination_config().max_limit.map_or(
            MAXIMUM_BATCH_SESSION_IDS,
            |limit| {
                usize::try_from(limit.max(1))
                    .unwrap_or(MAXIMUM_BATCH_SESSION_IDS)
                    .min(MAXIMUM_BATCH_SESSION_IDS)
            },
        );
        let mut triage_map = BTreeMap::new();
        let mut visit_map = BTreeMap::new();
        for chunk in session_ids.chunks(chunk_size) {
            let chunk_ids = chunk.to_vec();
            let kind = principal_kind.to_owned();
            let subject = principal_subject.to_owned();
            let chunk_limit =
                i64::try_from(chunk_ids.len()).map_err(|_| AiError::PersistenceFailed)?;
            let (triage_rows, visit_rows) = self
                .database
                .transaction(TransactionMode::Default, move |tx| {
                    Box::pin(async move {
                        let triage_rows = tx
                            .query::<AiSessionTriageRecord>()
                            .filter(AiSessionTriageRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    in_list: Some(chunk_ids.clone()),
                                    ..Default::default()
                                }),
                                principal_kind: Some(StringFilter {
                                    eq: Some(kind.clone()),
                                    ..Default::default()
                                }),
                                principal_subject: Some(StringFilter {
                                    eq: Some(subject.clone()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        let visit_rows = tx
                            .query::<AiSessionVisitRecord>()
                            .filter(AiSessionVisitRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    in_list: Some(chunk_ids),
                                    ..Default::default()
                                }),
                                principal_kind: Some(StringFilter {
                                    eq: Some(kind),
                                    ..Default::default()
                                }),
                                principal_subject: Some(StringFilter {
                                    eq: Some(subject),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(chunk_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        Ok((triage_rows, visit_rows))
                    })
                })
                .await
                .map_err(map_transaction)?;
            for row in triage_rows {
                if row.principal_kind != principal_kind
                    || row.principal_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                triage_map.insert(row.session_id, row);
            }
            for row in visit_rows {
                if row.principal_kind != principal_kind
                    || row.principal_subject != principal_subject
                {
                    return Err(AiError::PersistenceFailed);
                }
                visit_map.insert(row.session_id, row);
            }
        }
        Ok((triage_map, visit_map))
    }
}
