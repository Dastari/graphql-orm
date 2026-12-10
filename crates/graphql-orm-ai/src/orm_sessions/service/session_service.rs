//! [`AiSessionService`] trait implementation for [`OrmAiSessionService`].

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;
use uuid::Uuid;

use super::types::OrmAiSessionService;
use crate::{
    AiConversationBootstrap, AiError, AiMessageBlockView, AiMessageConnection, AiSessionConnection,
    AiSessionEventPage, AiSessionId, AiSessionService, AiSessionView, CreateAiSessionInput,
    RenameAiSessionInput, SendAiMessageInput, SendAiMessagePayload,
};

#[async_trait]
impl AiSessionService for OrmAiSessionService {
    async fn conversation_bootstrap(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        message_limit: i64,
        terminal_run_limit: i64,
        tool_call_limit: i64,
    ) -> Result<AiConversationBootstrap, AiError> {
        self.conversation_bootstrap_impl(
            principal,
            session_id,
            message_limit,
            terminal_run_limit,
            tool_call_limit,
        )
        .await
    }

    async fn sessions(
        &self,
        principal: &AuthPrincipal,
        page: ValidatedKeysetConnection,
    ) -> Result<AiSessionConnection, AiError> {
        self.sessions_impl(principal, page).await
    }

    async fn session_for_run(
        &self,
        principal: &AuthPrincipal,
        run_id: crate::AiRunId,
    ) -> Result<Option<AiSessionView>, AiError> {
        self.session_for_run_impl(principal, run_id).await
    }

    async fn session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<Option<AiSessionView>, AiError> {
        self.session_impl(principal, session_id).await
    }

    async fn messages(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        page: ValidatedKeysetConnection,
    ) -> Result<AiMessageConnection, AiError> {
        self.messages_impl(principal, session_id, page).await
    }

    async fn message_blocks(
        &self,
        principal: &AuthPrincipal,
        message_id: Uuid,
        after_block_index: Option<i64>,
        first: i64,
    ) -> Result<Vec<AiMessageBlockView>, AiError> {
        self.message_blocks_impl(principal, message_id, after_block_index, first)
            .await
    }

    async fn session_event_page(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        after_sequence: i64,
        first: i64,
    ) -> Result<AiSessionEventPage, AiError> {
        self.session_event_page_impl(principal, session_id, after_sequence, first)
            .await
    }

    async fn create_session(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        self.create_session_impl(principal, input).await
    }

    async fn pin_execution_selection(
        &self,
        principal: &AuthPrincipal,
        input: crate::PinAiSessionExecutionSelectionInput,
    ) -> Result<AiSessionView, AiError> {
        self.pin_execution_selection_impl(principal, input).await
    }

    async fn rename_session(
        &self,
        principal: &AuthPrincipal,
        input: RenameAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        self.rename_session_impl(principal, input).await
    }

    async fn archive_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        self.archive_session_impl(principal, session_id).await
    }

    async fn restore_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        self.restore_session_impl(principal, session_id).await
    }

    async fn delete_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<bool, AiError> {
        self.delete_session_impl(principal, session_id).await
    }

    async fn send_message(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError> {
        self.send_message_impl(principal, input).await
    }
}
