use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use super::{AiApprovalConnection, AiApprovalView, DecideAiApprovalInput, RevokeAiApprovalInput};
use crate::{AiApprovalId, AiError, AiSessionId};

/// Stable `InvalidInput` message for a decision (approve, deny or revoke) on
/// an approval whose run is no longer waiting for it.
///
/// Every transition out of `WaitingApproval` closes the run's open
/// approvals, so this is returned only for an approval left open by an
/// earlier release, or when the run closed between read and decision.
pub const AI_APPROVAL_RUN_NOT_WAITING: &str =
    "approval decision refused: the run is no longer waiting for this approval";

/// Authenticated, scope-aware approval lifecycle exposed to GraphQL.
#[async_trait]
pub trait AiApprovalService: Send + Sync {
    /// Lists a bounded approval window visible in one session.
    async fn approvals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiApprovalConnection, AiError>;

    /// Loads one visible approval.
    async fn approval(
        &self,
        principal: &AuthPrincipal,
        approval_id: AiApprovalId,
    ) -> Result<Option<AiApprovalView>, AiError>;

    /// Applies one CAS-bound human approval decision.
    async fn decide_approval(
        &self,
        principal: &AuthPrincipal,
        input: DecideAiApprovalInput,
    ) -> Result<AiApprovalView, AiError>;

    /// Revokes an approved but unconsumed grant.
    async fn revoke_approval(
        &self,
        principal: &AuthPrincipal,
        input: RevokeAiApprovalInput,
    ) -> Result<AiApprovalView, AiError>;
}
