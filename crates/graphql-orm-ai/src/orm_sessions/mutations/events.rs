//! Protected session-event and inbox-event payload preparation for session mutations.

use agql_auth::AuthPrincipal;
use serde_json::Value;
use uuid::Uuid;

use super::super::service::OrmAiSessionService;
use crate::orm_support::content_context;
use crate::{AiError, AiScope};

pub(super) struct ProtectedMutationEvents {
    pub(super) event_id: Uuid,
    pub(super) inbox_event_id: Uuid,
    pub(super) protected_event: Value,
    pub(super) protected_inbox_event: Value,
}

impl OrmAiSessionService {
    pub(super) async fn protect_mutation_events(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        payload: Value,
    ) -> Result<ProtectedMutationEvents, AiError> {
        let policy = self.protection_policy(principal, scope).await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    scope,
                ),
                payload.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    scope,
                ),
                payload,
            )
            .await?;
        Ok(ProtectedMutationEvents {
            event_id,
            inbox_event_id,
            protected_event,
            protected_inbox_event,
        })
    }
}
