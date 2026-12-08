use std::sync::Arc;

use async_graphql::{Context, ErrorExtensions, Object};
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use crate::{AiError, AiScopeInput};

use super::detail_filter::{AiUsageDetailFilter, AiUsageDetailFilterInput};
use super::query::{AiUsageRollupQuery, AiUsageRollupQueryInput};
use super::service::AiUsageRollupService;
use super::views::{AiUsageDetailConnection, AiUsageRollupView};

/// Composable authenticated query root for 5-channel usage details and bounded
/// IANA-timezone usage rollups.
///
/// Composes alongside [`crate::AiQueryRoot`] and/or [`crate::AiUsageQueryRoot`]
/// without field collisions and is automatically registered as an AI
/// control-plane root so model-invoked tools cannot reach it.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiUsageRollupQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiUsageRollupQueryRoot {
    /// Returns a bounded, IANA-timezone-aware usage rollup with 5-channel
    /// token totals, cache savings, and deduplicated session counts.
    async fn ai_usage_rollup(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        query: AiUsageRollupQueryInput,
    ) -> async_graphql::Result<AiUsageRollupView> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let query = AiUsageRollupQuery::try_from(query).map_err(extend)?;
        rollup_service(context)?
            .usage_rollup(&principal, scope.into(), query)
            .await
            .map_err(extend)
    }

    /// Returns a bounded keyset window of 5-channel usage detail facts.
    ///
    /// Supplying `created_from` and/or `created_to` in `filter` is recommended
    /// so ORM usage-entry scans remain bounded by
    /// `idx_graphql_orm_ai_usage_entries_created_id` (`created_at DESC, id DESC`).
    async fn ai_usage_details(
        &self,
        context: &Context<'_>,
        scope: AiScopeInput,
        #[graphql(default)] filter: AiUsageDetailFilterInput,
        #[graphql(default)] page: KeysetConnectionInput,
    ) -> async_graphql::Result<AiUsageDetailConnection> {
        let principal = agql_auth::principal_from_ctx(context)?;
        let filter = AiUsageDetailFilter::try_from(filter).map_err(extend)?;
        let page = if page == KeysetConnectionInput::default() {
            KeysetConnectionInput {
                first: Some(50),
                ..Default::default()
            }
        } else {
            page
        };
        let page = page.validate(50, 200).map_err(|error| (&error).extend())?;
        rollup_service(context)?
            .usage_details(&principal, scope.into(), filter, page)
            .await
            .map_err(extend)
    }
}

fn rollup_service(context: &Context<'_>) -> async_graphql::Result<Arc<dyn AiUsageRollupService>> {
    context
        .data::<Arc<dyn AiUsageRollupService>>()
        .cloned()
        .map_err(|_| {
            AiError::InvalidConfiguration("AI usage rollup service is not installed".to_owned())
                .extend()
        })
}

fn extend(error: AiError) -> async_graphql::Error {
    error.extend()
}
