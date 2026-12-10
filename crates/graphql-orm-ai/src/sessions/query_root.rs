use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::bootstrap::AiConversationBootstrap;
use super::context::{extend, service, triage_service};
use super::inputs::AiScopeInput;
use super::views::{
    AiMessageBlockView, AiMessageConnection, AiSessionConnection, AiSessionEventPage, AiSessionView,
};
use crate::{
    AiError, AiInboxEventPage, AiInboxService, AiSessionId, AiUsageConnection, AiUsageFilterInput,
};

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

fn inbox_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiInboxService>> {
    context
        .data_opt::<Arc<dyn AiInboxService>>()
        .cloned()
        .ok_or_else(|| {
            AiError::InvalidConfiguration("AI inbox service is not installed".to_owned()).extend()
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
