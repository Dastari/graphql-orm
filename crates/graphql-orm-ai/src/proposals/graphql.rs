use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use graphql_orm::graphql::pagination::KeysetConnectionInput;
use uuid::Uuid;

use super::{
    service::AiProposalService,
    types::{AiProposalConnection, AiProposalView, ReviewAiProposalInput},
};
use crate::{AiError, AiProposalId, AiSessionId};

/// Composable proposal query root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiProposalQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiProposalQueryRoot {
    /// Returns a bounded proposal window for one visible session.
    async fn ai_proposals(
        &self,
        context: &Context<'_>,
        session_id: Uuid,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiProposalConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        proposal_service(context)?
            .proposals(&principal, AiSessionId(session_id), page)
            .await
            .map_err(extend)
    }

    /// Returns one visible structured proposal.
    async fn ai_proposal(
        &self,
        context: &Context<'_>,
        id: Uuid,
    ) -> async_graphql::Result<Option<AiProposalView>> {
        let principal = agql_auth::principal_from_ctx(context)?;
        proposal_service(context)?
            .proposal(&principal, AiProposalId(id))
            .await
            .map_err(extend)
    }
}

/// Composable proposal mutation root.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiProposalMutationRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiProposalMutationRoot {
    /// Reviews staged AI-owned data; it never performs the domain mutation.
    async fn review_ai_proposal(
        &self,
        context: &Context<'_>,
        input: ReviewAiProposalInput,
    ) -> async_graphql::Result<AiProposalView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        proposal_service(context)?
            .review_proposal(&principal, input)
            .await
            .map_err(extend)
    }
}

fn proposal_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiProposalService>> {
    context
        .data::<Arc<dyn AiProposalService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI proposal service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
