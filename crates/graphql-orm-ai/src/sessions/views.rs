use async_graphql::{Enum, SimpleObject};
use graphql_orm::graphql::pagination::PageInfo;
use uuid::Uuid;

/// Bounded session shell.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionView {
    /// Immutable admitted execution choice; absent for legacy unbound sessions.
    pub execution_selection: Option<crate::AiSessionExecutionSelection>,
    /// Session ID.
    pub id: Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// User-visible title.
    pub title: String,
    /// Monotonic title revision used for compare-and-set updates.
    pub title_revision: i64,
    /// Active/archived/deleting state.
    pub state: String,
    /// Durable event stream head.
    pub stream_head: i64,
    /// Last activity timestamp in Unix seconds.
    pub last_activity_at: i64,
    /// Archive timestamp.
    pub archived_at: Option<i64>,
}

/// Session connection edge.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionEdge {
    /// Session node.
    pub node: AiSessionView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded session connection.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionConnection {
    /// Bounded edges.
    pub edges: Vec<AiSessionEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
    /// Authoritative activity for exactly this authorized page, independent of inbox retention.
    pub activity_snapshot: AiSessionActivitySnapshot,
}

/// Closed display state of the newest submitted run; never execution authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
pub enum AiSessionActivityState {
    /// Work is queued, running, retrying, or waiting on a tool/provider/subscription.
    #[graphql(name = "Working")]
    Working,
    /// The newest submitted run completed successfully.
    #[graphql(name = "Done")]
    Done,
    /// The session is empty or its newest run needs approval/reauthentication.
    #[graphql(name = "Prompt")]
    Prompt,
    /// The newest submitted run failed, was cancelled, or requires recovery.
    #[graphql(name = "Error")]
    Error,
}

/// Metadata-only activity for one authorized session.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionActivity {
    /// Authorized session identity.
    pub session_id: Uuid,
    /// Closed current state; absent when required durable run/message evidence is unavailable.
    pub state: Option<AiSessionActivityState>,
    /// Run selected by the newest durable message/retry request, never a late completion.
    pub run_id: Option<Uuid>,
    /// Actual sequence of the selected run's input message; explicit retry may reuse an older input.
    pub input_message_sequence: Option<i64>,
    /// Server timestamp when this run was queued, retained for elapsed displays.
    pub started_at: Option<i64>,
}

/// Bounded, current-principal activity snapshot paired with a session-list page.
#[derive(Clone, Debug, Default, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionActivitySnapshot {
    /// Stable principal-inbox horizon around the metadata reads. Ignore older replay
    /// for this snapshot; later activity events invalidate it rather than replacing
    /// newest-run state with the event of an older run.
    pub inbox_watermark: i64,
    /// One entry per visible page edge, in that edge order; never full conversation history.
    pub sessions: Vec<AiSessionActivity>,
}

/// Message shell; large content remains in separately windowed blocks.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiMessageView {
    /// Message ID.
    pub id: Uuid,
    /// Session ID.
    pub session_id: Uuid,
    /// Stable session sequence.
    pub sequence: i64,
    /// User/assistant/tool/system role.
    pub role: String,
    /// Safe author reference.
    pub author_subject: Option<String>,
    /// Producing run.
    pub run_id: Option<Uuid>,
    /// Protected/decrypted bounded preview, maximum 4 KiB.
    pub preview: String,
    /// Whether retention removed the protected preview and content blocks.
    pub content_purged: bool,
    /// Number of separately fetched blocks.
    pub block_count: i64,
    /// Completion state.
    pub completion_state: String,
    /// Creation timestamp.
    pub created_at: i64,
}

/// Message connection edge.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiMessageEdge {
    /// Message shell.
    pub node: AiMessageView,
    /// Opaque keyset cursor.
    pub cursor: String,
}

/// Bounded bidirectional message connection.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiMessageConnection {
    /// Bounded edges.
    pub edges: Vec<AiMessageEdge>,
    /// Relay page metadata.
    pub page_info: PageInfo,
}

/// One bounded message content block.
///
/// `content` is what the reading principal may see now, including what an
/// entity reference resolved to for that reader. `Debug` never prints it.
#[derive(Clone, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiMessageBlockView {
    /// Block ID.
    pub id: Uuid,
    /// Parent message.
    pub message_id: Uuid,
    /// Stable block order.
    pub block_index: i64,
    /// Block kind.
    pub kind: String,
    /// Authorized/decrypted JSON content.
    pub content: async_graphql::Json<serde_json::Value>,
    /// Original byte count.
    pub byte_count: i64,
    /// Original line count.
    pub line_count: i64,
}

impl std::fmt::Debug for AiMessageBlockView {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiMessageBlockView")
            .field("id", &self.id)
            .field("message_id", &self.message_id)
            .field("block_index", &self.block_index)
            .field("kind", &self.kind)
            .field("content", &"<redacted>")
            .field("byte_count", &self.byte_count)
            .field("line_count", &self.line_count)
            .finish()
    }
}

/// Durable event view.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionEventView {
    /// Event ID.
    pub id: Uuid,
    /// Session sequence.
    pub sequence: i64,
    /// Stable event type.
    pub event_type: String,
    /// Optional run.
    pub run_id: Option<Uuid>,
    /// Correlation identifier.
    pub correlation_id: String,
    /// Authorized/decrypted event payload.
    pub payload: async_graphql::Json<serde_json::Value>,
    /// Creation timestamp.
    pub created_at: i64,
}

/// Bounded durable event catch-up page.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiSessionEventPage {
    /// Events after the requested sequence.
    pub events: Vec<AiSessionEventView>,
    /// Watermark captured for replay/live handoff.
    pub watermark: i64,
    /// Whether another bounded page remains before the watermark.
    pub has_more: bool,
    /// Whether retention removed the requested sequence.
    pub reset_required: bool,
}
