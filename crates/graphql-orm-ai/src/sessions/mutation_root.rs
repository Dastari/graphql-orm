use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use uuid::Uuid;

use super::context::{extend, service, triage_service};
use super::inputs::{
    CreateAiSessionInput, RenameAiSessionInput, SendAiMessageInput, SendAiMessagePayload,
};
use super::views::AiSessionView;
use crate::{
    AcknowledgeAiRunFailureInput, AiError, AiRunCancellationService, AiRunCancellationView,
    AiRunDispositionService, AiRunDispositionView, AiSessionId, CancelAiRunInput, RetryAiRunInput,
};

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
