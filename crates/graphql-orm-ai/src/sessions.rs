//! Bounded per-user session GraphQL contract.

use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Enum, ErrorExtensions, InputObject, Object, SimpleObject};
use async_trait::async_trait;
use graphql_orm::graphql::pagination::{
    KeysetConnectionInput, PageInfo, ValidatedKeysetConnection,
};
use uuid::Uuid;

use crate::{
    AcknowledgeAiRunFailureInput, AiError, AiInboxEventPage, AiInboxService,
    AiRunCancellationService, AiRunCancellationView, AiRunDispositionService, AiRunDispositionView,
    AiScope, AiSessionId, AiUsageConnection, AiUsageFilterInput, CancelAiRunInput, RetryAiRunInput,
};

/// Scope input for session creation/configuration.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct AiScopeInput {
    /// Host-defined scope kind.
    pub kind: String,
    /// Host-defined scope ID.
    pub id: String,
    /// Optional tenant ID.
    pub tenant_id: Option<String>,
}

impl From<AiScopeInput> for AiScope {
    fn from(value: AiScopeInput) -> Self {
        Self {
            kind: value.kind,
            id: value.id,
            tenant_id: value.tenant_id,
        }
    }
}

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

/// Session creation input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct CreateAiSessionInput {
    /// Requested immutable choice, admitted by the host resolver.
    pub execution_selection: Option<crate::AiSessionExecutionSelectionInput>,
    /// Application scope.
    pub scope: AiScopeInput,
    /// Optional initial title.
    pub title: Option<String>,
}

/// Closed, server-controlled source for a session title update.
#[derive(Clone, Copy, Debug, Enum, PartialEq, Eq)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
pub enum AiSessionTitleActor {
    /// An authenticated owner used the ordinary rename mutation.
    User,
    /// A reviewed host worker completed the durable first-message title job.
    ReviewedTitleWorker,
}

impl AiSessionTitleActor {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ReviewedTitleWorker => "reviewed_title_worker",
        }
    }
}

/// Owner-authorized session-title update.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct RenameAiSessionInput {
    /// Session receiving the title.
    pub session_id: Uuid,
    /// New bounded user-visible title.
    pub title: String,
    /// Client-generated mutation idempotency key.
    pub client_mutation_id: Uuid,
    /// Optional exact title revision required by the caller.
    pub expected_title_revision: Option<i64>,
}

/// Message submission input.
#[derive(Clone, Debug, InputObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SendAiMessageInput {
    /// Session ID.
    pub session_id: Uuid,
    /// User text, bounded by service policy.
    pub text: String,
    /// Already-authorized AI attachment IDs.
    #[graphql(default)]
    pub attachment_ids: Vec<Uuid>,
    /// Client idempotency ID.
    pub client_message_id: Uuid,
    /// Structured references to host entities, bound to this message.
    ///
    /// A reference confers no authority. The host resolves each one as the
    /// sending principal; a reference that yields no data is dropped and
    /// reported in [`SendAiMessagePayload::reference_notices`]. A service with
    /// no [`crate::AiEntityReferenceRegistry`] rejects a non-empty list.
    #[graphql(default)]
    pub references: Vec<crate::AiEntityReferenceInput>,
}

/// Accepted message/run references.
#[derive(Clone, Debug, SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub struct SendAiMessagePayload {
    /// Persisted user message.
    pub message_id: Uuid,
    /// Queued run.
    pub run_id: Uuid,
    /// One typed notice per submitted reference that produced no data, in
    /// submission order. A notice never says whether the entity exists.
    pub reference_notices: Vec<crate::AiEntityReferenceNotice>,
}

/// Owner/scope-aware session backend. Implementations must use keyset-bounded
/// queries and never return data owned by another principal.
#[async_trait]
pub trait AiSessionService: Send + Sync {
    /// Returns one bounded authoritative conversation bootstrap suitable for
    /// replay from its watermark followed by live subscription.
    ///
    /// The returned `watermark` is a resume floor, not an equality point. Every
    /// durable effect at or before it is reflected in the snapshot, so a client
    /// that subscribes with `after_sequence = watermark` cannot miss an event.
    /// Run and tool-call rows may already reflect a later effect; those rows are
    /// identified state, so re-applying the replayed event that produced them is
    /// idempotent. The message window never leads the watermark.
    async fn conversation_bootstrap(
        &self,
        _principal: &AuthPrincipal,
        _session_id: AiSessionId,
        _message_limit: i64,
        _terminal_run_limit: i64,
        _tool_call_limit: i64,
    ) -> Result<AiConversationBootstrap, AiError> {
        Err(AiError::InvalidConfiguration(
            "AI conversation bootstrap is not implemented by this service".to_owned(),
        ))
    }

    /// Lists visible session shells.
    async fn sessions(
        &self,
        principal: &AuthPrincipal,
        page: ValidatedKeysetConnection,
    ) -> Result<AiSessionConnection, AiError>;

    /// Resolves a run to its currently visible session shell for host policy.
    ///
    /// This bounded lookup returns no messages, tool arguments, results or
    /// credentials. Implementations must apply the same current owner, tenant
    /// and scope checks as [`Self::session`]; a run ID is never an access grant.
    /// Archived shells retain their state so execution policy can reject them.
    ///
    /// # Errors
    /// Returns a safe persistence/access error when current visibility cannot
    /// be established. Unsupported implementations return no visible session.
    async fn session_for_run(
        &self,
        _principal: &AuthPrincipal,
        _run_id: crate::AiRunId,
    ) -> Result<Option<AiSessionView>, AiError> {
        Ok(None)
    }

    /// Loads one visible session shell.
    async fn session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionView>, AiError>;

    /// Loads a bounded bidirectional message-shell window.
    async fn messages(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiMessageConnection, AiError>;

    /// Loads a bounded block window for one visible message.
    async fn message_blocks(
        &self,
        principal: &AuthPrincipal,
        message_id: Uuid,
        after_block_index: Option<i64>,
        first: i64,
    ) -> Result<Vec<AiMessageBlockView>, AiError>;

    /// Loads durable events for reconnect/catch-up.
    async fn session_event_page(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiSessionEventPage, AiError>;

    /// Creates an owner-only session.
    async fn create_session(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiSessionInput,
    ) -> Result<AiSessionView, AiError>;

    /// Pins a proven idle legacy session. Existing bound selections are immutable.
    async fn pin_execution_selection(
        &self,
        _principal: &AuthPrincipal,
        _input: crate::PinAiSessionExecutionSelectionInput,
    ) -> Result<AiSessionView, AiError> {
        Err(AiError::SessionExecutionUnavailable)
    }

    /// Renames an owner-visible session and appends its durable event and
    /// principal-inbox notification atomically.
    async fn rename_session(
        &self,
        _principal: &AuthPrincipal,
        _input: RenameAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        Err(AiError::InvalidConfiguration(
            "AI session rename is not implemented by this service".to_owned(),
        ))
    }

    /// Archives a visible owned session.
    async fn archive_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError>;

    /// Restores an archived owned session.
    async fn restore_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError>;

    /// Starts content/blob purge for an owned session.
    async fn delete_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<bool, AiError>;

    /// Persists a user message and queues its fenced run atomically.
    async fn send_message(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError>;
}

/// Composable AI query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiQueryRoot {
    /// Returns one owner-authorized bounded authoritative bootstrap. Clients
    /// begin durable replay strictly after the returned watermark, drain to
    /// the captured head, and then attach live subscription.
    async fn ai_conversation_bootstrap(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        message_limit: Option<i64>,
        terminal_run_limit: Option<i64>,
        tool_call_limit: Option<i64>,
    ) -> async_graphql::Result<AiConversationBootstrap> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .conversation_bootstrap(
                &principal,
                AiSessionId(session_id),
                message_limit.unwrap_or(50),
                terminal_run_limit.unwrap_or(20),
                tool_call_limit.unwrap_or(100),
            )
            .await
            .map_err(extend)
    }

    /// Returns a lazily opened, current-policy, descriptor-bounded tool result
    /// preview when the exact tool explicitly permits browser presentation.
    async fn ai_tool_call_result_preview(
        &self,
        context: &Context<'_>,
        input: crate::AiToolCallResultPreviewInput,
    ) -> async_graphql::Result<Option<crate::AiToolCallResultPreviewView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        tool_result_preview_service(context)?
            .result_preview(&principal, input)
            .await
            .map_err(extend)
    }

    /// Returns a bounded keyset window of immutable provider usage.
    async fn ai_usage(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        #[graphql(default)] filter: AiUsageFilterInput,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiUsageConnection> {
        crate::resolve_usage(context, scope, filter, page).await
    }

    /// Returns bounded session shells.
    async fn ai_sessions(
        &self,
        context: &Context<'_>,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiSessionConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        service(context)?
            .sessions(&principal, page)
            .await
            .map_err(extend)
    }

    /// Returns one session shell, never full history.
    async fn ai_session(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<Option<AiSessionView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .session(&principal, AiSessionId(id))
            .await
            .map_err(extend)
    }

    /// Returns a bounded bidirectional message window.
    async fn ai_messages(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiMessageConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let page = if page == KeysetConnectionInput::default() {
            KeysetConnectionInput {
                last: Some(50),
                ..KeysetConnectionInput::default()
            }
        } else {
            page
        };
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        service(context)?
            .messages(&principal, AiSessionId(session_id), page)
            .await
            .map_err(extend)
    }

    /// Returns a bounded message-block window.
    async fn ai_message_blocks(
        &self,
        context: &Context<'_>,
        message_id: Uuid,
        after_block_index: Option<i64>,
        first: Option<i64>,
    ) -> async_graphql::Result<Vec<AiMessageBlockView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let first = first.unwrap_or(20);
        if !(1..=100).contains(&first) || after_block_index.is_some_and(|value| value < 0) {
            return Err(AiError::InvalidInput("invalid message-block window".to_owned()).extend());
        }
        service(context)?
            .message_blocks(&principal, message_id, after_block_index, first)
            .await
            .map_err(extend)
    }

    /// Returns a bounded durable catch-up page.
    async fn ai_session_event_page(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        after_sequence: Option<i64>,
        first: Option<i64>,
    ) -> async_graphql::Result<AiSessionEventPage> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let after_sequence = after_sequence.unwrap_or(0);
        let first = first.unwrap_or(100);
        if after_sequence < 0 || after_sequence > i64::from(i32::MAX) || !(1..=500).contains(&first)
        {
            return Err(AiError::InvalidInput("invalid event window".to_owned()).extend());
        }
        service(context)?
            .session_event_page(&principal, AiSessionId(session_id), after_sequence, first)
            .await
            .map_err(extend)
    }

    /// Returns a bounded cross-session inbox catch-up page for the current
    /// principal.
    async fn ai_inbox_event_page(
        &self,
        context: &Context<'_>,
        after_sequence: Option<i64>,
        first: Option<i64>,
    ) -> async_graphql::Result<AiInboxEventPage> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let after_sequence = after_sequence.unwrap_or(0);
        let first = first.unwrap_or(100);
        if after_sequence < 0 || after_sequence > i64::from(i32::MAX) || !(1..=500).contains(&first)
        {
            return Err(AiError::InvalidInput("invalid inbox event window".to_owned()).extend());
        }
        inbox_service(context)?
            .inbox_event_page(&principal, after_sequence, first)
            .await
            .map_err(extend)
    }

    /// Returns the calling principal's triage and visit/unread state for one
    /// visible session.
    async fn ai_session_triage(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
    ) -> async_graphql::Result<Option<crate::AiSessionTriageView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .session_triage(&principal, AiSessionId(session_id))
            .await
            .map_err(extend)
    }

    /// Returns the calling principal's triage and visit/unread state for up to
    /// 200 distinct sessions in submission order, identically omitting
    /// nonexistent, non-owned, deleted, and policy-denied sessions.
    async fn ai_sessions_triage(
        &self,
        context: &Context<'_>,
        session_ids: Vec<Uuid>,
    ) -> async_graphql::Result<Vec<crate::AiSessionTriageView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        if session_ids.len() > 200 {
            return Err(AiError::InvalidInput(
                "session triage batch exceeds 200 sessions".to_owned(),
            )
            .extend());
        }
        triage_service(context)?
            .sessions_triage(
                &principal,
                session_ids.into_iter().map(AiSessionId).collect(),
            )
            .await
            .map_err(extend)
    }

    /// Returns a bounded page of visible sessions paired with the calling
    /// principal's triage and visit/unread state, ordered deterministically
    /// with pinned sessions first.
    ///
    /// The caller's pinned and currently-snoozed rows are always driven from
    /// the triage table under the same access policy so old pinned or snoozed
    /// sessions outside the recent-activity scan window (default 500 sessions)
    /// are never silently dropped. Queries that can match sessions without
    /// triage rows (such as unfiltered or `unread` lists) scan up to the
    /// configured session bound and report `scanTruncated` when additional
    /// older sessions or triage rows remain outside that scan window.
    async fn ai_triage_sessions(
        &self,
        context: &Context<'_>,
        #[graphql(default)] filter: crate::AiSessionTriageFilterInput,
        limit: Option<i64>,
    ) -> async_graphql::Result<crate::AiSessionTriagePage> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let limit = limit.unwrap_or(50);
        if !(1..=200).contains(&limit) {
            return Err(
                AiError::InvalidInput("invalid session triage list limit".to_owned()).extend(),
            );
        }
        triage_service(context)?
            .list_triage_sessions(&principal, filter, limit)
            .await
            .map_err(extend)
    }
}

/// Composable AI mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiMutationRoot {
    /// Requests an owner-authorized durable cancellation for one active run.
    async fn cancel_ai_run(
        &self,
        context: &Context<'_>,
        input: CancelAiRunInput,
    ) -> async_graphql::Result<AiRunCancellationView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        cancellation_service(context)?
            .request_cancellation(&principal, input)
            .await
            .map_err(extend)
    }

    /// Authors a new run for the same durable user message as one failed run.
    ///
    /// This is not a resume: the failed run stays terminal and every audit row
    /// it produced is preserved. The request is refused when the server cannot
    /// prove re-execution is safe.
    async fn retry_ai_run(
        &self,
        context: &Context<'_>,
        input: RetryAiRunInput,
    ) -> async_graphql::Result<AiRunDispositionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        disposition_service(context)?
            .retry_run(&principal, input)
            .await
            .map_err(extend)
    }

    /// Durably dismisses one failed run's failure without deleting history.
    async fn acknowledge_ai_run_failure(
        &self,
        context: &Context<'_>,
        input: AcknowledgeAiRunFailureInput,
    ) -> async_graphql::Result<AiRunDispositionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        disposition_service(context)?
            .acknowledge_run_failure(&principal, input)
            .await
            .map_err(extend)
    }

    /// Creates a private owner-only session.
    async fn create_ai_session(
        &self,
        context: &Context<'_>,
        input: CreateAiSessionInput,
    ) -> async_graphql::Result<AiSessionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .create_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Explicitly pins an owned legacy session when exact durable evidence proves its selection.
    async fn pin_ai_session_execution_selection(
        &self,
        context: &Context<'_>,
        input: crate::PinAiSessionExecutionSelectionInput,
    ) -> async_graphql::Result<AiSessionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .pin_execution_selection(&principal, input)
            .await
            .map_err(extend)
    }

    /// Renames an owned session through a durable compare-and-set update.
    async fn rename_ai_session(
        &self,
        context: &Context<'_>,
        input: RenameAiSessionInput,
    ) -> async_graphql::Result<AiSessionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .rename_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Archives a session.
    async fn archive_ai_session(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<AiSessionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .archive_session(&principal, AiSessionId(id))
            .await
            .map_err(extend)
    }

    /// Restores an archived session.
    async fn restore_ai_session(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<AiSessionView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .restore_session(&principal, AiSessionId(id))
            .await
            .map_err(extend)
    }

    /// Starts session content/blob purge.
    async fn delete_ai_session(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<bool> {
        let principal = agql_auth::principal_from_ctx(context)?;
        service(context)?
            .delete_session(&principal, AiSessionId(id))
            .await
            .map_err(extend)
    }

    /// Persists a message and queues a run.
    async fn send_ai_message(
        &self,
        context: &Context<'_>,
        input: SendAiMessageInput,
    ) -> async_graphql::Result<SendAiMessagePayload> {
        let principal = agql_auth::principal_from_ctx(context)?;
        if input.text.is_empty()
            || input.text.len() > 256 * 1024
            || input.attachment_ids.len() > 10
            || input.references.len() > crate::entity_references::MAXIMUM_ENTITY_REFERENCES
        {
            return Err(
                AiError::InvalidInput("message exceeds configured limits".to_owned()).extend(),
            );
        }
        service(context)?
            .send_message(&principal, input)
            .await
            .map_err(extend)
    }

    /// Settles an active session (or defers cleanly until turn end while a run
    /// is active).
    async fn settle_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::SettleAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .settle_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Unsettles an active session and clears any pending turn-end settle.
    async fn unsettle_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::UnsettleAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .unsettle_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Pins an active session with an explicit or deterministic sort key.
    async fn pin_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::PinAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .pin_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Unpins an active session.
    async fn unpin_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::UnpinAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .unpin_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Snoozes an active session until a bounded future Unix timestamp.
    async fn snooze_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::SnoozeAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .snooze_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Wakes a snoozed active session immediately.
    async fn unsnooze_ai_session(
        &self,
        context: &Context<'_>,
        input: crate::UnsnoozeAiSessionInput,
    ) -> async_graphql::Result<crate::AiSessionTriageView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .unsnooze_session(&principal, input)
            .await
            .map_err(extend)
    }

    /// Records the calling principal's lightweight visit/read cursor without
    /// mutating session timestamps or event streams.
    async fn mark_ai_session_visited(
        &self,
        context: &Context<'_>,
        input: crate::MarkAiSessionVisitedInput,
    ) -> async_graphql::Result<crate::AiSessionVisitView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .mark_session_visited(&principal, input)
            .await
            .map_err(extend)
    }

    /// Explicitly marks a visible session unread for the calling principal
    /// without mutating session timestamps or event streams.
    async fn mark_ai_session_unread(
        &self,
        context: &Context<'_>,
        input: crate::MarkAiSessionUnreadInput,
    ) -> async_graphql::Result<crate::AiSessionVisitView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        triage_service(context)?
            .mark_session_unread(&principal, input)
            .await
            .map_err(extend)
    }
}

fn service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiSessionService>> {
    context
        .data::<Arc<dyn AiSessionService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI session service is not installed".to_owned()).extend()
        })
}

fn inbox_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiInboxService>> {
    context
        .data_opt::<Arc<dyn AiInboxService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI inbox service is not installed".to_owned()).extend()
        })
}

fn cancellation_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiRunCancellationService>> {
    context
        .data_opt::<Arc<dyn AiRunCancellationService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI run cancellation service is not installed".to_owned())
                .extend()
        })
}

fn disposition_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn AiRunDispositionService>> {
    context
        .data_opt::<Arc<dyn AiRunDispositionService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI run disposition service is not installed".to_owned())
                .extend()
        })
}

fn tool_result_preview_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn crate::AiToolCallResultPreviewService>> {
    context
        .data_opt::<Arc<dyn crate::AiToolCallResultPreviewService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration(
                "AI tool result preview service is not installed".to_owned(),
            )
            .extend()
        })
}

fn triage_service(
    context: &Context<'_>,
) -> async_graphql::Result<Arc<dyn crate::AiSessionTriageService>> {
    context
        .data_opt::<Arc<dyn crate::AiSessionTriageService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI session triage service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
