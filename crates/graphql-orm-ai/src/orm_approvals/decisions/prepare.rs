use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::OrmPublicError;
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::service::OrmAiApprovalService;
use super::super::support::canonical_second;
use super::super::types::HIGH_IMPACT_RISK;
use crate::orm_support::{content_context, map_orm};
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiToolCallRecord};
use crate::{AiApprovalAction, AiError};

pub(super) struct PreparedDecisionTransition {
    pub(super) id: Uuid,
    pub(super) expected_version: i64,
    pub(super) expected_states: &'static [&'static str],
    pub(super) next_state: &'static str,
    pub(super) now: OffsetDateTime,
    pub(super) event_id: Uuid,
    pub(super) actor_subject: String,
    pub(super) protected_event: serde_json::Value,
    pub(super) record_decision: bool,
    pub(super) event_type: &'static str,
}

impl OrmAiApprovalService {
    pub(super) async fn prepare_decision_transition(
        &self,
        principal: &AuthPrincipal,
        id: Uuid,
        expected_version: i64,
        action: AiApprovalAction,
        expected_states: &'static [&'static str],
        next_state: &'static str,
    ) -> Result<(AuthPrincipal, PreparedDecisionTransition), AiError> {
        if expected_version < 0 {
            return Err(AiError::InvalidInput(
                "invalid approval decision version".to_owned(),
            ));
        }
        let principal = self.current_request_principal(principal).await?;
        let current = AiApprovalRecord::find_by_id(&self.database, &id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let (scope, policy, _, _) = self.visible_context(&principal, &current, action).await?;
        let now = canonical_second(self.clock.now());
        // Visibility (including the tenant predicate) is settled above. A
        // decision that lost to the run's closure (cancellation, completion,
        // recovery) gets the stable refusal, not the version conflict the
        // closure's approval update would otherwise cause.
        let call = AiToolCallRecord::find_by_id(&self.database, &current.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::Conflict)?;
        // HighImpact risk forces step-up whatever the approval row recorded,
        // so an approval staged without the flag cannot be decided without it.
        if current.recent_mfa_required || call.risk == HIGH_IMPACT_RISK {
            self.require_recent_mfa(&principal)?;
        }
        if call.approval_id == Some(current.id) {
            let run = AiRunRecord::find_by_id(&self.database, &call.run_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
            if run.session_id == current.session_id
                && run.state != crate::AiRunState::WaitingApproval.as_str()
            {
                return Err(AiError::InvalidInput(
                    crate::AI_APPROVAL_RUN_NOT_WAITING.to_owned(),
                ));
            }
        }
        if current.row_version != expected_version
            || !expected_states.contains(&current.state.as_str())
            || current.expires_at <= now.unix_timestamp()
        {
            return Err(AiError::Conflict);
        }
        let event_id = Uuid::new_v4();
        let actor_subject = principal.subject().to_owned();
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                serde_json::json!({
                    "approvalId": id,
                    "state": next_state,
                    "actorSubject": actor_subject
                }),
            )
            .await?;
        let record_decision = expected_states.contains(&"pending");
        let event_type = if next_state == "revoked" {
            "approval_revoked"
        } else {
            "approval_decided"
        };
        Ok((
            principal,
            PreparedDecisionTransition {
                id,
                expected_version,
                expected_states,
                next_state,
                now,
                event_id,
                actor_subject,
                protected_event,
                record_decision,
                event_type,
            },
        ))
    }
}
