//! Provider-session binding record lookup helpers.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;

/// Loads the single provider-session binding of one session.
pub(in crate::orm_provider_session) async fn load_single_session_binding(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
) -> Result<AiProviderSessionBindingRecord, OrmPublicError> {
    let records = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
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
    if records.len() > 1 {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    records
        .into_iter()
        .next()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))
}
