use async_graphql::SimpleObject;
use uuid::Uuid;

use super::views::{AiMessageView, AiSessionView};

/// Safe authoritative run state included in conversation bootstrap.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiConversationRunSummary {
    /// Run identifier.
    pub id: Uuid,
    /// User message that initiated the run.
    pub input_message_id: Uuid,
    /// Closed durable run state.
    pub state: String,
    /// Current attempt when active or last attempted.
    pub attempt_id: Option<Uuid>,
    /// Current/terminal fence generation.
    pub lease_generation: i64,
    /// Bounded public terminal code, never an error body.
    pub outcome_code: Option<String>,
    /// Durable failure disposition, when this terminal outcome was acknowledged
    /// or superseded by a retry. The source state remains intact for audit.
    /// Clients must not surface an actionable failure when this is present;
    /// replayed disposition events are monotonic even across older snapshots.
    pub failure_disposition: Option<crate::AiRunDisposition>,
    /// Creation timestamp.
    pub created_at: i64,
}

/// Safe current tool-call state included in conversation bootstrap.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiConversationToolCallSummary {
    /// Tool-call identifier.
    pub id: Uuid,
    /// Owning run.
    pub run_id: Uuid,
    /// Stable public capability identifier.
    pub tool_id: String,
    /// Durable call state.
    pub state: String,
    /// Bounded safe outcome/authorization code.
    pub outcome_code: Option<String>,
    /// Provider turn index.
    pub provider_turn_index: i64,
    /// Tool order in that turn.
    pub tool_call_index: i64,
    /// Creation timestamp.
    pub created_at: i64,
    /// Completion timestamp.
    pub completed_at: Option<i64>,
}

/// Safe provider activity necessary to render an active/recent turn.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiConversationProviderActivitySummary {
    /// Owning run.
    pub run_id: Uuid,
    /// Provider family.
    pub provider_kind: String,
    /// Exact provider model.
    pub provider_model: String,
    /// Latest durable activity state.
    pub state: String,
    /// Latest safe activity timestamp.
    pub updated_at: i64,
}

/// One bounded owner-authorized authoritative conversation bootstrap.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiConversationBootstrap {
    /// Current session shell and scope.
    pub session: AiSessionView,
    /// Newest bounded message window in display order.
    pub messages: Vec<AiMessageView>,
    /// Opaque cursor usable as `before` for the next older message page.
    pub backward_cursor: Option<String>,
    /// Whether older messages remain.
    pub has_older_messages: bool,
    /// Durable event resume floor captured before this state was assembled.
    ///
    /// Subscribe with `after_sequence = watermark`. Run and tool-call rows may
    /// already reflect events after it; replaying those is idempotent because
    /// both are identified state. Messages never lead it.
    pub watermark: i64,
    /// All active runs admitted by the bootstrap bound.
    pub active_runs: Vec<AiConversationRunSummary>,
    /// Recently terminal run outcomes, newest last.
    pub terminal_runs: Vec<AiConversationRunSummary>,
    /// Tool calls for the active/recent runs only.
    pub tool_calls: Vec<AiConversationToolCallSummary>,
    /// Safe provider activity for the active/recent runs only.
    pub provider_activity: Vec<AiConversationProviderActivitySummary>,
    /// Retention or a bootstrap bound prevents exact reconstruction.
    pub reset_required: bool,
}
