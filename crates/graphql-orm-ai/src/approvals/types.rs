use async_graphql::{Enum, InputObject, SimpleObject};
use graphql_orm::graphql::pagination::PageInfo;
use uuid::Uuid;

/// Human approval decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiApprovalDecision {
    /// Approve one exact future consumption.
    Approve,
    /// Deny the pending action.
    Deny,
}

/// Authorized/decrypted approval view.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiApprovalView {
    /// Approval identifier.
    pub id: Uuid,
    /// Bound tool-call identifier.
    pub tool_call_id: Uuid,
    /// Owning session.
    pub session_id: Uuid,
    /// Server-generated canonical action preview.
    pub canonical_preview: async_graphql::Json<serde_json::Value>,
    /// Pending/approved/`resume_claimed`/denied/expired/revoked/consumed state.
    pub state: String,
    /// Whether approval required recent MFA.
    pub recent_mfa_required: bool,
    /// Human approver subject after a decision.
    pub approver_subject: Option<String>,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Exclusive expiry in Unix seconds.
    pub expires_at: i64,
    /// Decision time in Unix seconds.
    pub decided_at: Option<i64>,
    /// One-shot consumption time in Unix seconds.
    pub consumed_at: Option<i64>,
    /// Current CAS version.
    pub row_version: i64,
}

/// Approval connection edge.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiApprovalEdge {
    /// Approval node.
    pub node: AiApprovalView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded approval connection.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiApprovalConnection {
    /// Bounded edges.
    pub edges: Vec<AiApprovalEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
}

/// CAS-bound approval decision input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct DecideAiApprovalInput {
    /// Approval identifier.
    pub id: Uuid,
    /// Approve or deny.
    pub decision: AiApprovalDecision,
    /// Exact row version rendered with the canonical preview.
    pub expected_version: i64,
}

/// CAS-bound approval revocation input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct RevokeAiApprovalInput {
    /// Approval identifier.
    pub id: Uuid,
    /// Exact row version observed by the revoker.
    pub expected_version: i64,
}
