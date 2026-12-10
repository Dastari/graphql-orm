use async_graphql::{Enum, InputObject, SimpleObject};
use graphql_orm::graphql::pagination::PageInfo;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Human review state for a proposal/item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Enum)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiProposalReviewDecision {
    /// Accepted as proposed.
    Accept,
    /// Accepted after a human edit.
    AcceptEdited,
    /// Rejected.
    Reject,
}

/// Bounded proposal shell and authorized structured content.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProposalView {
    /// Proposal identifier.
    pub id: Uuid,
    /// Owning session.
    pub session_id: Uuid,
    /// Producing run.
    pub run_id: Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope identifier.
    pub scope_id: String,
    /// Registered proposal type.
    pub proposal_type: String,
    /// Registered schema version.
    pub schema_version: String,
    /// Authorized/decrypted structured proposal payload.
    pub payload: async_graphql::Json<serde_json::Value>,
    /// Redacted provenance references.
    pub sources: async_graphql::Json<serde_json::Value>,
    /// Validated logical review-item count.
    pub item_count: i64,
    /// Pending/accepted/rejected/applied/expired lifecycle state.
    pub state: String,
    /// Safe creator subject.
    pub created_by_subject: String,
    /// Human reviewer subject.
    pub reviewed_by_subject: Option<String>,
    /// Application resource reference recorded after normal mutation commit.
    pub applied_resource_ref: Option<String>,
    /// Authoritative ordinary application audit reference.
    pub application_audit_ref: Option<String>,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Review time in Unix seconds.
    pub reviewed_at: Option<i64>,
    /// Optional exclusive expiry in Unix seconds.
    pub expires_at: Option<i64>,
    /// Current CAS version.
    pub row_version: i64,
}

/// Proposal connection edge.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProposalEdge {
    /// Proposal node.
    pub node: AiProposalView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded proposal connection.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiProposalConnection {
    /// Bounded edges.
    pub edges: Vec<AiProposalEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
}

/// Whole-proposal review input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct ReviewAiProposalInput {
    /// Proposal identifier.
    pub id: Uuid,
    /// Accept, accept with an edited structured payload, or reject.
    pub decision: AiProposalReviewDecision,
    /// Human-edited replacement payload, required only for `AcceptEdited`.
    pub edited_payload: Option<async_graphql::Json<serde_json::Value>>,
    /// Logical item count for an edited replacement payload.
    pub edited_item_count: Option<i64>,
    /// Exact CAS version displayed to the reviewer.
    pub expected_version: i64,
}
