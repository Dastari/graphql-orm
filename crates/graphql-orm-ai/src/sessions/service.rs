use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::bootstrap::AiConversationBootstrap;
use super::inputs::{
    CreateAiSessionInput, RenameAiSessionInput, SendAiMessageInput, SendAiMessagePayload,
};
use super::views::{
    AiMessageBlockView, AiMessageConnection, AiSessionConnection, AiSessionEventPage, AiSessionView,
};
use crate::{AiError, AiSessionId};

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
