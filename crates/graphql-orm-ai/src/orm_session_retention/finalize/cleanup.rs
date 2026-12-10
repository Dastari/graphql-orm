use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::support::{
    MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS, MAXIMUM_SESSION_VISIT_DELETES_PER_PASS,
    MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS, delete_ids_exact,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiSessionTitleMutationRecord, AiSessionTitleMutationRecordWhereInput, AiSessionTitleWorkRecord,
    AiSessionTitleWorkRecordWhereInput, AiSessionTriageRecord, AiSessionTriageRecordWhereInput,
    AiSessionVisitRecord, AiSessionVisitRecordWhereInput,
};

pub(super) async fn delete_session_metadata_rows(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let title_work = tx
        .query::<AiSessionTitleWorkRecord>()
        .filter(AiSessionTitleWorkRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if title_work.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    for work in title_work {
        if !tx
            .delete_by_id::<AiSessionTitleWorkRecord>(&work.id)
            .await
            .map_err(OrmPublicError::from)?
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }

    let title_mutations = tx
        .query::<AiSessionTitleMutationRecord>()
        .filter(AiSessionTitleMutationRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let mutation_page_was_full =
        i64::try_from(title_mutations.len()).ok() == Some(MAXIMUM_TITLE_MUTATION_DELETES_PER_PASS);
    if !title_mutations.is_empty() {
        let title_mutation_ids = title_mutations
            .into_iter()
            .map(|mutation| mutation.id)
            .collect::<Vec<_>>();
        delete_ids_exact::<AiSessionTitleMutationRecord>(tx, &title_mutation_ids).await?;
        if !mutation_page_was_full {
            let remaining = tx
                .query::<AiSessionTitleMutationRecord>()
                .filter(AiSessionTitleMutationRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(1)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            if !remaining.is_empty() {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            }
        }
    }
    if mutation_page_was_full {
        return Ok(false);
    }

    let triage_rows = tx
        .query::<AiSessionTriageRecord>()
        .filter(AiSessionTriageRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let triage_page_was_full =
        i64::try_from(triage_rows.len()).ok() == Some(MAXIMUM_SESSION_TRIAGE_DELETES_PER_PASS);
    let triage_ids = triage_rows
        .into_iter()
        .map(|triage| triage.id)
        .collect::<Vec<_>>();
    delete_ids_exact::<AiSessionTriageRecord>(tx, &triage_ids).await?;
    if triage_page_was_full {
        return Ok(false);
    }

    let visit_rows = tx
        .query::<AiSessionVisitRecord>()
        .filter(AiSessionVisitRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(MAXIMUM_SESSION_VISIT_DELETES_PER_PASS)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let visit_page_was_full =
        i64::try_from(visit_rows.len()).ok() == Some(MAXIMUM_SESSION_VISIT_DELETES_PER_PASS);
    let visit_ids = visit_rows
        .into_iter()
        .map(|visit| visit.id)
        .collect::<Vec<_>>();
    delete_ids_exact::<AiSessionVisitRecord>(tx, &visit_ids).await?;
    if visit_page_was_full {
        return Ok(false);
    }

    Ok(true)
}
