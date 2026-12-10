use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::pagination::ValidatedKeysetConnection;

use crate::{AiError, AiScope};

use super::detail_filter::AiUsageDetailFilter;
use super::query::AiUsageRollupQuery;
use super::views::{AiUsageDetailConnection, AiUsageRollupView};

/// Authenticated bounded usage rollup and 5-channel detail reporting service.
#[async_trait]
pub trait AiUsageRollupService: Send + Sync {
    /// Returns a bounded, IANA-timezone-aware usage rollup under current
    /// [`crate::AiUsageAccessPolicy`] authority.
    ///
    /// # Errors
    ///
    /// Returns an error for denied scope/tenant access, invalid filters,
    /// exceeded scan bounds, corrupt persisted rows, arithmetic overflow, or
    /// database failure.
    async fn usage_rollup(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        query: AiUsageRollupQuery,
    ) -> Result<AiUsageRollupView, AiError>;

    /// Returns one bounded keyset page of 5-channel usage detail facts under
    /// current [`crate::AiUsageAccessPolicy`] authority.
    ///
    /// For ORM-sourced rows, `idx_graphql_orm_ai_usage_entries_created_id`
    /// indexes `(created_at DESC, id DESC)` without a scope prefix, so callers
    /// should supply `created_from` and/or `created_to` in `filter` to keep
    /// database scans bounded on sparse scopes.
    ///
    /// # Errors
    ///
    /// Returns an error for denied scope/tenant access, invalid filters,
    /// corrupt persisted rows, or database failure.
    async fn usage_details(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        filter: AiUsageDetailFilter,
        page: ValidatedKeysetConnection,
    ) -> Result<AiUsageDetailConnection, AiError>;
}
