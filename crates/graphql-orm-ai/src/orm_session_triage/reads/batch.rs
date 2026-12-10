//! Batched per-principal triage read lookup.

use std::collections::BTreeSet;

use agql_auth::AuthPrincipal;

use super::super::service::OrmAiSessionTriageService;
use super::super::views::build_triage_view;
use super::MAXIMUM_BATCH_SESSION_IDS;
use crate::orm_support::principal_identity;
use crate::{AiError, AiSessionAction, AiSessionId, AiSessionTriageView};

impl OrmAiSessionTriageService {
    pub(in crate::orm_session_triage) async fn sessions_triage_impl(
        &self,
        principal: &AuthPrincipal,
        session_ids: Vec<AiSessionId>,
    ) -> Result<Vec<AiSessionTriageView>, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if session_ids.len() > MAXIMUM_BATCH_SESSION_IDS {
            return Err(AiError::InvalidInput(
                "session triage batch exceeds 200 sessions".to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for id in &session_ids {
            if id.0.is_nil() || !seen.insert(id.0) {
                return Err(AiError::InvalidInput(
                    "invalid or duplicate session ID".to_owned(),
                ));
            }
        }
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut visible = Vec::with_capacity(session_ids.len());
        for session_id in session_ids {
            if let Some(session) = self
                .visible_session_for_batch(principal, session_id, AiSessionAction::Read)
                .await?
            {
                visible.push(session);
            }
        }
        let (principal_kind, principal_subject) = principal_identity(principal);
        let visible_ids = visible.iter().map(|s| s.id).collect::<Vec<_>>();
        let (triage_map, visit_map) = self
            .load_triage_and_visit_maps(&principal_kind, principal_subject, &visible_ids)
            .await?;
        let now = self.now_unix();
        let mut views = Vec::with_capacity(visible.len());
        for session in &visible {
            views.push(build_triage_view(
                session,
                triage_map.get(&session.id),
                visit_map.get(&session.id),
                now,
            )?);
        }
        Ok(views)
    }
}
