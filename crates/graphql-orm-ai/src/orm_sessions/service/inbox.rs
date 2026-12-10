//! Durable owner inbox stream watermark lookup.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;

use super::types::OrmAiSessionService;
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persistence::AiInboxStreamRecord;

impl OrmAiSessionService {
    pub(in crate::orm_sessions) async fn inbox_head(
        &self,
        kind: &str,
        subject: &str,
    ) -> Result<i64, AiError> {
        let kind = kind.to_owned();
        let subject = subject.to_owned();
        let stream_id = crate::orm_inbox::inbox_stream_id(&kind, &subject);
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let stream = tx
                        .find_by_id::<AiInboxStreamRecord>(&stream_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let Some(stream) = stream else {
                        return Ok(0);
                    };
                    if stream.principal_kind != kind
                        || stream.principal_subject != subject
                        || stream.stream_head < 0
                        || stream.minimum_retained_sequence < 1
                        || stream.minimum_retained_sequence > stream.stream_head.saturating_add(1)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    Ok(stream.stream_head)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
