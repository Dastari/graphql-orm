//! Single-session per-principal triage read lookup.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;

use super::super::service::OrmAiSessionTriageService;
use super::super::views::{build_triage_view, triage_record_id, visit_record_id};
use crate::orm_support::{map_transaction, principal_identity};
use crate::persistence::{AiSessionTriageRecord, AiSessionVisitRecord};
use crate::{AiError, AiSessionAction, AiSessionId, AiSessionTriageView};

impl OrmAiSessionTriageService {
    pub(in crate::orm_session_triage) async fn session_triage_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionTriageView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_id.0.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let Some(session) = self
            .visible_session(principal, session_id, AiSessionAction::Read)
            .await?
        else {
            return Ok(None);
        };
        let (principal_kind, principal_subject) = principal_identity(principal);
        let triage_id = triage_record_id(session.id, &principal_kind, principal_subject);
        let visit_id = visit_record_id(session.id, &principal_kind, principal_subject);
        let (triage, visit) = self
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let triage = tx
                        .find_by_id::<AiSessionTriageRecord>(&triage_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let visit = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((triage, visit))
                })
            })
            .await
            .map_err(map_transaction)?;
        if let Some(record) = &triage
            && (record.session_id != session.id
                || record.principal_kind != principal_kind
                || record.principal_subject != principal_subject)
        {
            return Err(AiError::PersistenceFailed);
        }
        if let Some(record) = &visit
            && (record.session_id != session.id
                || record.principal_kind != principal_kind
                || record.principal_subject != principal_subject)
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(Some(build_triage_view(
            &session,
            triage.as_ref(),
            visit.as_ref(),
            self.now_unix(),
        )?))
    }
}
