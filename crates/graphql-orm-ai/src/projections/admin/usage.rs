//! Counts only. Never register the detailed usage service's result type here.

use std::collections::BTreeSet;

use agql_auth::AuthPrincipal;
use async_graphql::{Context, Object, Result, SimpleObject};
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::{Db, Read, SCOPE_ROW_BOUND, current, forbidden};
use crate::custody_field_policy::custody_database;
use crate::orm_read_bounds::keyset_window;
use crate::orm_support::{principal_identity, record_scope};
use crate::orm_usage::usage_filter;
use crate::persistence::{AiSessionRecord, AiSessionRecordWhereInput, AiUsageEntryRecord};
use crate::projections::policy::VISIBLE_SESSION_STATES;
use crate::{AiSessionAction, AiSessionId, AiUsageAccessPolicy, AiUsageFilter, AiUsageReadAccess};

#[derive(SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
struct AiUsageSummary {
    created_at: i64,
    input_tokens: i64,
    cached_input_tokens: i64,
    output_tokens: i64,
    tool_units: i64,
    image_units: i64,
}

/// Optional settled usage list. Requires [`crate::AiAdminProjection::with_usage_summaries`].
#[derive(Default, Clone, Copy)]
pub struct AiUsageSummaryQueryRoot;

#[graphql_orm::graphql_orm_root_fields]
#[cfg_attr(
    graphql_case_pascal,
    Object(rename_fields = "PascalCase", rename_args = "PascalCase")
)]
#[cfg_attr(not(graphql_case_pascal), Object)]
impl AiUsageSummaryQueryRoot {
    /// Counts from the newest 100 matching internal facts with readable sessions.
    async fn ai_usage_summaries(
        &self,
        ctx: &Context<'_>,
        first: Option<i32>,
    ) -> Result<Vec<AiUsageSummary>> {
        let read = Read::new(ctx, |config| config.usage.as_deref())?;
        let (principal, audience) = read.audience(ctx).await?;
        let limit = read.limit(first)?;
        let rows = read
            .summaries(&custody_database(read.db.clone()), &principal, audience)
            .await;
        // Never release a whole-scope result under a newly narrowed grant.
        let (_, latest) = read.audience(ctx).await?;
        if latest != audience {
            return Err(forbidden());
        }
        let mut rows = rows.map_err(OrmPublicError::into_graphql_error)?;
        rows.truncate(limit);
        Ok(rows)
    }
}

impl Read<'_, &dyn AiUsageAccessPolicy> {
    async fn audience(&self, ctx: &Context<'_>) -> Result<(AuthPrincipal, AiUsageReadAccess)> {
        let principal = self.principal(ctx).await?;
        let audience = self
            .policy
            .read_access(&principal, &self.binding.scope)
            .await;
        if audience == AiUsageReadAccess::Denied || !current(&self.binding.principal) {
            return Err(forbidden());
        }
        Ok((principal, audience))
    }

    async fn summaries(
        &self,
        db: &Db,
        principal: &AuthPrincipal,
        audience: AiUsageReadAccess,
    ) -> std::result::Result<Vec<AiUsageSummary>, OrmPublicError> {
        let scope = &self.binding.scope;
        let filter = usage_filter(
            principal,
            scope.clone(),
            audience,
            &AiUsageFilter::default(),
        );
        // Use a fixed candidate window so a smaller client limit cannot
        // single out a hidden session. Never scan indefinitely to fill it.
        let maximum = db.pagination_config().max_limit;
        let page = KeysetConnectionInput {
            first: Some(SCOPE_ROW_BOUND),
            ..Default::default()
        };
        let facts = keyset_window(maximum, page.clone(), |chunk| {
            AiUsageEntryRecord::keyset_connection_page(db, filter.clone(), chunk)
        })
        .await?;
        let (kind, subject) = principal_identity(principal);
        let whole = audience == AiUsageReadAccess::WholeScope;
        let mut candidates = Vec::new();
        let mut ids = BTreeSet::new();
        for edge in facts.edges {
            let row = edge.node;
            let Some(id) = row.session_id else { continue };
            if row.scope_kind != scope.kind
                || row.scope_id != scope.id
                || row.tenant_id != scope.tenant_id
                || (!whole && (row.principal_kind != kind || row.principal_subject != subject))
            {
                continue;
            }
            ids.insert(id);
            candidates.push((
                (id, row.principal_kind, row.principal_subject),
                AiUsageSummary {
                    created_at: row.created_at,
                    input_tokens: row.input_tokens,
                    cached_input_tokens: row.cached_input_tokens,
                    output_tokens: row.output_tokens,
                    tool_units: row.tool_units,
                    image_units: row.image_units,
                },
            ));
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        // Load the distinct parents through the same policy-bearing handle.
        // No database transaction is held across host callbacks.
        let sessions = AiSessionRecordWhereInput {
            id: Some(UuidFilter {
                in_list: Some(ids.into_iter().collect()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let parents = keyset_window(maximum, page, |chunk| {
            AiSessionRecord::keyset_connection_page(db, sessions.clone(), chunk)
        })
        .await?;
        let mut readable = BTreeSet::new();
        for edge in parents.edges {
            let session = edge.node;
            if session.deleted_at.is_some()
                || !VISIBLE_SESSION_STATES.contains(&session.state.as_str())
                || record_scope(&session) != *scope
            {
                continue;
            }
            if self
                .binding
                .installation
                .access
                .can_access_session(principal, AiSessionId(session.id), AiSessionAction::Read)
                .await
                .is_allowed()
            {
                // Settlement binds the usage principal to the session owner.
                // Check that relationship even for a whole-scope viewer.
                readable.insert((
                    session.id,
                    session.owner_principal_kind,
                    session.owner_subject,
                ));
            }
        }
        Ok(candidates
            .into_iter()
            .filter_map(|(owner, summary)| readable.contains(&owner).then_some(summary))
            .collect())
    }
}
