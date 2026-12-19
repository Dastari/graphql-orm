//! Private read-only repository mappings for administrative lists.
//!
//! Each mapping selects only the approved columns plus the exact scope and
//! budget-principal columns needed to validate persisted scope keys and exclude
//! personal policies. Disallowed columns (display names, endpoints, credential
//! references, data policies, limits, provisioner metadata and row versions)
//! are not mapped and are never selected.

#![allow(missing_docs)]

use std::any::Any;

use async_graphql::{Context, Result};
use graphql_orm::db::Database;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::AccessContext;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{
    Entity, EntityAccessKind, EntityAccessSurface, EntityPolicy, FieldPolicy, ReadPredicate,
    ReadVisibility, ReadVisibilityCapability, RowPolicy,
};
use graphql_orm::prelude::RepositoryEntity;
use uuid::Uuid;

use super::{AiBudgetPolicySummary, AiProviderProfileSummary, Read};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::{AiOrmBackend, AiScope, ai_scope_key};

const SCOPE_ROW_BOUND: usize = super::SCOPE_ROW_BOUND as usize;
const SCOPE_LOOKAHEAD: i64 = super::SCOPE_ROW_BOUND + 1;

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    repository_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_budget_policies",
        plural = "AiAdminBudgetPolicyRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    repository_entity(
        backend = "postgres",
        table = "graphql_orm_ai_budget_policies",
        plural = "AiAdminBudgetPolicyRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    repository_entity(
        backend = "mssql",
        table = "graphql_orm_ai_budget_policies",
        plural = "AiAdminBudgetPolicyRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false,
        exact_string_filters = true
    )
)]
struct AiAdminBudgetPolicyRow {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: Uuid,
    #[filterable(type = "string")]
    scope_key: String,
    scope_kind: String,
    scope_id: String,
    tenant_id: Option<String>,
    principal_kind: Option<String>,
    principal_subject: Option<String>,
    interval_kind: String,
    maximum_input_tokens: Option<i64>,
    maximum_output_tokens: Option<i64>,
    maximum_tool_units: Option<i64>,
    maximum_image_units: Option<i64>,
    maximum_cost_microunits: Option<i64>,
    maximum_runs: Option<i64>,
    enabled: bool,
    updated_at: i64,
}

#[derive(RepositoryEntity, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    repository_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_provider_profiles",
        plural = "AiAdminProviderProfileRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    repository_entity(
        backend = "postgres",
        table = "graphql_orm_ai_provider_profiles",
        plural = "AiAdminProviderProfileRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    repository_entity(
        backend = "mssql",
        table = "graphql_orm_ai_provider_profiles",
        plural = "AiAdminProviderProfileRows",
        default_sort = "id ASC",
        schema_policy = "external_read_only",
        backup = false,
        exact_string_filters = true
    )
)]
struct AiAdminProviderProfileRow {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    id: Uuid,
    #[filterable(type = "string")]
    scope_key: String,
    scope_kind: String,
    scope_id: String,
    tenant_id: Option<String>,
    provider_kind: String,
    enabled: bool,
    updated_at: i64,
}

/// Private repository-only policy used on a short-lived clone after `Read::authorize`
/// has already validated the host handle, policies and scope grants.
#[derive(Clone)]
struct AdminRowPolicy {
    entity: &'static str,
    scope: ReadPredicate,
}

impl AdminRowPolicy {
    fn allows(&self, entity_name: &'static str, policy_key: Option<&'static str>) -> bool {
        entity_name == self.entity && policy_key.is_none()
    }
}

impl EntityPolicy<AiOrmBackend> for AdminRowPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, Result<bool>> {
        let allowed = self.allows(entity_name, policy_key)
            && kind == EntityAccessKind::Read
            && surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }
}

impl RowPolicy<AiOrmBackend> for AdminRowPolicy {
    fn read_visibility_capability(
        &self,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
    ) -> ReadVisibilityCapability {
        if self.allows(entity_name, policy_key) {
            ReadVisibilityCapability::Complete
        } else {
            ReadVisibilityCapability::ResidualOnly
        }
    }

    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, Result<ReadVisibility>> {
        let allowed =
            self.allows(entity_name, policy_key) && surface == EntityAccessSurface::Repository;
        Box::pin(async move {
            if allowed {
                Ok(ReadVisibility::Complete(self.scope.clone()))
            } else {
                Err(super::forbidden())
            }
        })
    }

    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, Result<bool>> {
        let allowed =
            self.allows(entity_name, policy_key) && surface == EntityAccessSurface::Repository;
        Box::pin(async move { Ok(allowed) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

impl FieldPolicy<AiOrmBackend> for AdminRowPolicy {
    fn can_read_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
        _value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }

    fn can_read_repository_field<'a>(
        &'a self,
        _access: Option<AccessContext<'a>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _field_name: &'static str,
        policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, Result<bool>> {
        let allowed = self.allows(entity_name, policy_key);
        Box::pin(async move { Ok(allowed) })
    }

    fn can_write_repository_field<'a>(
        &'a self,
        _access: Option<AccessContext<'a>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
        _value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

fn admin_database(
    db: &Database<AiOrmBackend>,
    entity: &'static str,
    scope: ReadPredicate,
) -> Database<AiOrmBackend> {
    let mut handle = db.clone();
    let policy = AdminRowPolicy { entity, scope };
    handle.set_entity_policy(policy.clone());
    handle.set_row_policy(policy.clone());
    handle.set_field_policy(policy);
    handle
}

fn valid_persisted_scope(
    expected: &AiScope,
    expected_key: &str,
    row_key: &str,
    row_kind: &str,
    row_id: &str,
    row_tenant: Option<&str>,
) -> bool {
    if row_key != expected_key
        || row_kind != expected.kind
        || row_id != expected.id
        || row_tenant != expected.tenant_id.as_deref()
    {
        return false;
    }
    let stored = AiScope {
        kind: row_kind.to_owned(),
        id: row_id.to_owned(),
        tenant_id: row_tenant.map(str::to_owned),
    };
    ai_scope_key(&stored) == expected_key
}

fn scope_overflow() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::PageLimitExceeded).into_graphql_error()
}

fn corrupt_scope() -> async_graphql::Error {
    OrmPublicError::new(OrmErrorCode::InternalError).into_graphql_error()
}

pub(super) async fn budgets(
    read: &Read<'_>,
    id: Option<Uuid>,
    enabled: Option<bool>,
    limit: usize,
) -> Result<Vec<AiBudgetPolicySummary>> {
    let scope = &read.binding.scope;
    let exact_scope_key = ai_scope_key(scope);
    let filter = AiAdminBudgetPolicyRowWhereInput {
        scope_key: Some(StringFilter {
            eq: Some(exact_scope_key.clone()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let db = admin_database(
        read.db,
        AiAdminBudgetPolicyRow::entity_name(),
        ReadPredicate::from_filter::<AiOrmBackend, _>(&filter)?,
    );
    let mut rows = AiAdminBudgetPolicyRow::query(&db)
        .default_order()
        .internal_limit(SCOPE_LOOKAHEAD)
        .fetch_all()
        .await
        .map_err(|error| OrmPublicError::from(error).into_graphql_error())?;

    if rows.len() > SCOPE_ROW_BOUND {
        return Err(scope_overflow());
    }
    if rows.iter().any(|row| {
        !valid_persisted_scope(
            scope,
            &exact_scope_key,
            &row.scope_key,
            &row.scope_kind,
            &row.scope_id,
            row.tenant_id.as_deref(),
        )
    }) {
        return Err(corrupt_scope());
    }

    rows.retain(|row| row.principal_kind.is_none() && row.principal_subject.is_none());
    if let Some(id) = id {
        rows.retain(|row| row.id == id);
    }
    if let Some(enabled) = enabled {
        rows.retain(|row| row.enabled == enabled);
    }
    rows.sort_by_key(|row| row.id);
    rows.truncate(limit);

    Ok(rows
        .into_iter()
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

pub(super) async fn profiles(
    read: &Read<'_>,
    id: Option<Uuid>,
    enabled: Option<bool>,
    limit: usize,
) -> Result<Vec<AiProviderProfileSummary>> {
    let scope = &read.binding.scope;
    let exact_scope_key = ai_scope_key(scope);
    let filter = AiAdminProviderProfileRowWhereInput {
        scope_key: Some(StringFilter {
            eq: Some(exact_scope_key.clone()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let db = admin_database(
        read.db,
        AiAdminProviderProfileRow::entity_name(),
        ReadPredicate::from_filter::<AiOrmBackend, _>(&filter)?,
    );
    let mut rows = AiAdminProviderProfileRow::query(&db)
        .default_order()
        .internal_limit(SCOPE_LOOKAHEAD)
        .fetch_all()
        .await
        .map_err(|error| OrmPublicError::from(error).into_graphql_error())?;

    if rows.len() > SCOPE_ROW_BOUND {
        return Err(scope_overflow());
    }
    if rows.iter().any(|row| {
        !valid_persisted_scope(
            scope,
            &exact_scope_key,
            &row.scope_key,
            &row.scope_kind,
            &row.scope_id,
            row.tenant_id.as_deref(),
        )
    }) {
        return Err(corrupt_scope());
    }

    if let Some(id) = id {
        rows.retain(|row| row.id == id);
    }
    if let Some(enabled) = enabled {
        rows.retain(|row| row.enabled == enabled);
    }
    rows.sort_by_key(|row| row.id);
    rows.truncate(limit);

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
