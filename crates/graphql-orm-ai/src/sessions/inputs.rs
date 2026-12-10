use async_graphql::{Enum, InputObject, SimpleObject};
use uuid::Uuid;

use crate::AiScope;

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
