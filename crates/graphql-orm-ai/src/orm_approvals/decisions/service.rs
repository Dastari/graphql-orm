use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::super::service::OrmAiApprovalService;
use crate::{
    AiApprovalAction, AiApprovalConnection, AiApprovalDecision, AiApprovalId, AiApprovalService,
    AiApprovalView, AiError, AiSessionId, DecideAiApprovalInput, RevokeAiApprovalInput,
};

impl OrmAiApprovalService {
    async fn transition_decision(
        &self,
        principal: &AuthPrincipal,
        id: Uuid,
        expected_version: i64,
        action: AiApprovalAction,
        expected_states: &'static [&'static str],
        next_state: &'static str,
    ) -> Result<AiApprovalView, AiError> {
        let (principal, prepared) = self
            .prepare_decision_transition(
                principal,
                id,
                expected_version,
                action,
                expected_states,
                next_state,
            )
            .await?;
        let updated = self.commit_decision_transition(prepared).await?;
        self.view(&principal, &updated).await
    }
}

#[async_trait]
impl AiApprovalService for OrmAiApprovalService {
    async fn approvals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiApprovalConnection, AiError> {
        self.list_approvals(principal, session_id, page).await
    }

    async fn approval(
        &self,
        principal: &AuthPrincipal,
        approval_id: AiApprovalId,
    ) -> Result<Option<AiApprovalView>, AiError> {
        self.get_approval(principal, approval_id).await
    }

    async fn decide_approval(
        &self,
        principal: &AuthPrincipal,
        input: DecideAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        let next_state = match input.decision {
            AiApprovalDecision::Approve => "approved",
            AiApprovalDecision::Deny => "denied",
        };
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Decide,
            &["pending"],
            next_state,
        )
        .await
    }

    async fn revoke_approval(
        &self,
        principal: &AuthPrincipal,
        input: RevokeAiApprovalInput,
    ) -> Result<AiApprovalView, AiError> {
        self.transition_decision(
            principal,
            input.id,
            input.expected_version,
            AiApprovalAction::Revoke,
            &["approved", "resume_claimed"],
            "revoked",
        )
        .await
    }
}
