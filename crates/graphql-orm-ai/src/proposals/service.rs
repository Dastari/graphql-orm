use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use serde::{Deserialize, Serialize};

use super::types::{AiProposalConnection, AiProposalView, ReviewAiProposalInput};
use crate::{AiError, AiProposalId, AiScope, AiSessionId};

/// Proposal lifecycle action evaluated by the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiProposalAction {
    /// Persist a validated model-produced proposal for a current run.
    Create,
    /// Read proposal shells and protected structured content.
    Read,
    /// Accept, edit, or reject a staged proposal.
    Review,
    /// Link an already-committed ordinary application mutation.
    RecordAppliedOutcome,
}

/// Host-owned proposal authorization policy.
///
/// Repository session/scope/tenant checks remain mandatory after this policy
/// allows an action.
#[async_trait]
pub trait AiProposalAccessPolicy: Send + Sync {
    /// Decides one exact proposal lifecycle action.
    async fn can_access_proposal(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        session_id: AiSessionId,
        action: AiProposalAction,
    ) -> bool;
}

/// Trusted application outcome after its normal domain mutation commits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiProposalAppliedOutcome {
    /// Proposal being linked.
    pub proposal_id: AiProposalId,
    /// Application resource type.
    pub resource_type: String,
    /// Application resource ID.
    pub resource_id: String,
    /// Authoritative application audit reference.
    pub application_audit_ref: String,
    /// Current human reviewer/applying subject.
    pub applied_by_subject: String,
}

/// Trusted service for recording an outcome after the host's ordinary domain
/// mutation succeeds. It never performs the domain mutation itself.
#[async_trait]
pub trait AiProposalOutcomeRecorder: Send + Sync {
    /// Links a committed domain outcome to its reviewed proposal.
    async fn record_applied_outcome(
        &self,
        principal: &AuthPrincipal,
        outcome: AiProposalAppliedOutcome,
    ) -> Result<(), AiError>;
}

/// Authenticated, scope-aware proposal lifecycle.
///
/// Implementations stage suggestions only. They must never perform an
/// application domain mutation while reviewing or recording a proposal.
#[async_trait]
pub trait AiProposalService: AiProposalOutcomeRecorder + Send + Sync {
    /// Lists a bounded proposal window visible in one session.
    async fn proposals(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiProposalConnection, AiError>;

    /// Loads one visible proposal.
    async fn proposal(
        &self,
        principal: &AuthPrincipal,
        proposal_id: AiProposalId,
    ) -> Result<Option<AiProposalView>, AiError>;

    /// Applies one CAS-bound human review decision to staged AI-owned data.
    async fn review_proposal(
        &self,
        principal: &AuthPrincipal,
        input: ReviewAiProposalInput,
    ) -> Result<AiProposalView, AiError>;
}
