//! Read-only results for authorized administrative lists. Keep the backing
//! records and all policy interpretation inside configuration. The caller
//! checks both AI grants before admission and again before release.

use async_graphql::SimpleObject;
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use uuid::Uuid;

use super::ScopeReadError;
use super::audit::scope_key;
use super::budget_policies::read_budget_rows;
use super::provider_profile_policy::compatible_profile;
use super::provider_profiles::read_provider_rows;
use crate::custody_field_policy::custody_database;
use crate::{AiError, AiOrmBackend, AiScope};

/// Scope-wide configured ceilings.
#[derive(SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub(crate) struct AiBudgetPolicySummary {
    pub(crate) id: Uuid,
    interval_kind: String,
    pub(crate) enabled: bool,
    updated_at: i64,
    maximum_input_tokens: Option<i64>,
    maximum_output_tokens: Option<i64>,
    maximum_tool_units: Option<i64>,
    maximum_image_units: Option<i64>,
    maximum_cost_microunits: Option<i64>,
    maximum_runs: Option<i64>,
}

/// Configured provider availability.
#[derive(SimpleObject)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
pub(crate) struct AiProviderProfileSummary {
    pub(crate) id: Uuid,
    provider_kind: String,
    pub(crate) enabled: bool,
    updated_at: i64,
}

fn summary_error(error: ScopeReadError) -> OrmPublicError {
    OrmPublicError::new(match error {
        ScopeReadError::Overflow(_) => OrmErrorCode::PageLimitExceeded,
        ScopeReadError::Failed(AiError::Forbidden) => OrmErrorCode::Forbidden,
        ScopeReadError::Failed(_) => OrmErrorCode::InternalError,
    })
}

pub(crate) async fn budgets(
    db: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Vec<AiBudgetPolicySummary>, OrmPublicError> {
    let rows = read_budget_rows(&custody_database(db.clone()), scope)
        .await
        .map_err(summary_error)?;
    Ok(rows
        .into_iter()
        .filter(|row| row.principal_kind.is_none() && row.principal_subject.is_none())
        .map(|row| AiBudgetPolicySummary {
            id: row.id,
            interval_kind: row.interval_kind,
            enabled: row.enabled,
            updated_at: row.updated_at,
            maximum_input_tokens: row.maximum_input_tokens,
            maximum_output_tokens: row.maximum_output_tokens,
            maximum_tool_units: row.maximum_tool_units,
            maximum_image_units: row.maximum_image_units,
            maximum_cost_microunits: row.maximum_cost_microunits,
            maximum_runs: row.maximum_runs,
        })
        .collect())
}

pub(crate) async fn profiles(
    db: &Database<AiOrmBackend>,
    scope: &AiScope,
) -> Result<Vec<AiProviderProfileSummary>, OrmPublicError> {
    let rows = read_provider_rows(&custody_database(db.clone()), scope)
        .await
        .map_err(summary_error)?;
    let key = scope_key(scope);
    // Enforce exact stored components in addition to the service's key
    // lookup. Validate even disabled profiles and rows outside the client page.
    for row in &rows {
        if row.scope_key != key
            || row.scope_kind != scope.kind
            || row.scope_id != scope.id
            || row.tenant_id != scope.tenant_id
            || compatible_profile(row).is_err()
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    }
    Ok(rows
        .into_iter()
        .map(|row| AiProviderProfileSummary {
            id: row.id,
            provider_kind: row.provider_kind,
            enabled: row.enabled,
            updated_at: row.updated_at,
        })
        .collect())
}
