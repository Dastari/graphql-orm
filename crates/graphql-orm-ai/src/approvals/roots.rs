use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::{
    AiApprovalConnection, AiApprovalService, AiApprovalView, DecideAiApprovalInput,
    RevokeAiApprovalInput,
};
use crate::{AiApprovalId, AiError, AiSessionId};

/// Composable approval query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiApprovalQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiApprovalQueryRoot {
    /// Returns a bounded approval window for one visible session.
    async fn ai_approvals(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiApprovalConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        approval_service(context)?
            .approvals(&principal, AiSessionId(session_id), page)
            .await
            .map_err(extend)
    }

    /// Returns one visible approval and its canonical preview.
    async fn ai_approval(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<Option<AiApprovalView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        approval_service(context)?
            .approval(&principal, AiApprovalId(id))
            .await
            .map_err(extend)
    }
}

/// Composable approval mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiApprovalMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiApprovalMutationRoot {
    /// Approves or denies one exact pending action.
    async fn decide_ai_approval(
        &self,
        context: &Context<'_>,
        input: DecideAiApprovalInput,
    ) -> async_graphql::Result<AiApprovalView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        approval_service(context)?
            .decide_approval(&principal, input)
            .await
            .map_err(extend)
    }

    /// Revokes an approved, unconsumed grant.
    async fn revoke_ai_approval(
        &self,
        context: &Context<'_>,
        input: RevokeAiApprovalInput,
    ) -> async_graphql::Result<AiApprovalView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        approval_service(context)?
            .revoke_approval(&principal, input)
            .await
            .map_err(extend)
    }
}

fn approval_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiApprovalService>> {
    context
        .data::<Arc<dyn AiApprovalService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI approval service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
