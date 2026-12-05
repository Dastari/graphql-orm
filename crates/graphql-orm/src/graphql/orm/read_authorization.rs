//! Shared authorization for the fields a read argument references.
//!
//! A `where` predicate, an `orderBy` term and a full-text search source each
//! reveal information about a field even when the response never selects it.
//! Every generated surface therefore authorizes those fields with the same
//! field read policy as a selected field, before any SQL runs. Relation
//! traversal additionally enforces the target entity's own auth mode and
//! operation scopes.

use super::dialect::SqlDialect;
use super::query::{DatabaseEntity, DatabaseFilter, DatabaseOrderBy, Entity, FromSqlRow};
use super::search::SearchableEntity;
use super::{DbAuthContext, EntityAccessKind, EntityAccessSurface, OrmBackend, SqlValue};
use crate::db::Database;
use crate::graphql::errors::{
    OrmErrorCode, OrmPublicError, graphql_error_from_callback, graphql_error_from_sqlx,
    sqlx_error_from_graphql,
};

fn forbidden() -> async_graphql::Error {
    OrmPublicError::forbidden().into_graphql_error()
}

fn misconfigured(detail: &'static str) -> OrmPublicError {
    OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured).with_internal(detail)
}

/// Authorize the fields of `T` that a read argument references.
///
/// A filter predicate, an order term or a search source reveals a field's
/// value even when the response never selects the field. Call this before
/// running any SQL built from such an argument, with the public field
/// identities the argument names: [`DatabaseFilter::referenced_fields`] for a
/// generated filter and [`DatabaseOrderBy::referenced_fields`] for a generated
/// order input. Generated resolvers call it for every `where`, `orderBy` and
/// bulk-write filter.
///
/// Each field is checked with [`Database::can_read_field`], with the field's
/// declared read policy key and no record (`record` is `None`), exactly as a
/// selected field is checked before rows are read. Duplicate names are
/// checked once. An empty list authorizes nothing and succeeds.
///
/// # Errors
///
/// Returns a `FORBIDDEN` error when a field is denied or is not declared in
/// `T`'s field policy metadata ([`Entity::repository_field_policies`]). A
/// field policy callback failure is passed through the callback sanitizer,
/// so its detail never reaches the client; an authored refusal keeps its
/// public code. Every failure refuses the whole argument.
///
/// # Example
///
/// ```ignore
/// use graphql_orm::graphql::orm::{authorize_read_fields, DatabaseFilter, DatabaseOrderBy};
///
/// // In a host resolver that accepts a generated `TicketWhereInput` and
/// // `TicketOrderByInput`, before building the query:
/// let mut fields = filter.referenced_fields();
/// fields.extend(order.referenced_fields());
/// authorize_read_fields::<Ticket, _>(db, ctx, fields).await?;
/// ```
pub async fn authorize_read_fields<T, B>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    fields: impl IntoIterator<Item = &'static str>,
) -> async_graphql::Result<()>
where
    T: Entity,
    B: OrmBackend,
{
    let mut fields = fields.into_iter().collect::<Vec<_>>();
    fields.sort_unstable();
    fields.dedup();
    for field_name in fields {
        let field = T::repository_field_policies()
            .iter()
            .find(|field| field.api_name == field_name)
            .ok_or_else(forbidden)?;
        let allowed = db
            .can_read_field(
                ctx,
                T::entity_name(),
                field.api_name,
                field.read_policy,
                None,
            )
            .await
            .map_err(graphql_error_from_callback)?;
        if !allowed {
            return Err(forbidden());
        }
    }
    Ok(())
}

/// Authorize every field referenced by a generated filter and order terms.
///
/// Callers prepare related-row filters and relation count terms first; this
/// helper covers the scalar fields those inputs name.
#[doc(hidden)]
pub async fn authorize_read_arguments<T, B, F, O>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    filter: Option<&F>,
    orders: &[O],
) -> async_graphql::Result<()>
where
    T: Entity,
    B: OrmBackend,
    F: DatabaseFilter,
    O: DatabaseOrderBy,
{
    let mut fields = Vec::new();
    if let Some(filter) = filter {
        fields.extend(filter.referenced_fields());
    }
    for order in orders {
        fields.extend(order.referenced_fields());
    }
    authorize_read_fields::<T, B>(db, ctx, fields).await
}

/// One authorization requirement contributed by a full-text search source.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchSourcePolicy {
    /// Read access to an entity whose rows contribute search text.
    Entity {
        entity_name: &'static str,
        read_policy: Option<&'static str>,
    },
    /// Read access to one field under one policy key.
    Field {
        entity_name: &'static str,
        field_name: &'static str,
        policy_key: Option<&'static str>,
    },
    /// A source whose policy metadata could not be resolved.
    Unresolved,
}

/// How a search request is authorized.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum SearchAccess<'a, 'ctx> {
    /// A generated GraphQL search root.
    Graphql(&'a async_graphql::Context<'ctx>),
    /// A repository search without a GraphQL request.
    Repository,
}

/// Collect the authorization requirements of every search source of `T`.
///
/// Local fields and JSON paths require the field's read policy and, when
/// declared, its `searchable(policy)`/`search_json(policy)` key. Relation
/// sources require what the entity's generated metadata reports for them.
#[doc(hidden)]
pub fn search_source_policies<T>() -> Vec<SearchSourcePolicy>
where
    T: Entity + SearchableEntity,
{
    let Some(index) = T::search_index() else {
        return Vec::new();
    };
    let entity_name = T::entity_name();
    let mut sources = Vec::new();
    let local = index
        .fields
        .iter()
        .map(|field| (field.field_name, field.policy))
        .chain(
            index
                .json_paths
                .iter()
                .map(|path| (path.field_name, path.policy)),
        );
    for (rust_name, search_policy) in local {
        let Some(field) = T::repository_field_policies()
            .iter()
            .find(|field| field.rust_name == rust_name)
        else {
            sources.push(SearchSourcePolicy::Unresolved);
            continue;
        };
        sources.push(SearchSourcePolicy::Field {
            entity_name,
            field_name: field.api_name,
            policy_key: field.read_policy,
        });
        if search_policy.is_some() {
            sources.push(SearchSourcePolicy::Field {
                entity_name,
                field_name: field.api_name,
                policy_key: search_policy,
            });
        }
    }
    if !index.relations.is_empty() {
        match T::search_relation_source_policies() {
            Some(relations) => sources.extend(relations),
            None => sources.push(SearchSourcePolicy::Unresolved),
        }
    }
    let mut unique = Vec::with_capacity(sources.len());
    for source in sources {
        if !unique.contains(&source) {
            unique.push(source);
        }
    }
    unique
}

/// Authorize every full-text search source of `T` before any search SQL.
///
/// A caller denied any source cannot search the entity at all: the search
/// document combines every source, so a partial search would still match
/// text from the denied one.
#[doc(hidden)]
pub async fn authorize_search_sources<T, B>(
    db: &Database<B>,
    access: SearchAccess<'_, '_>,
) -> async_graphql::Result<()>
where
    T: Entity + SearchableEntity,
    B: OrmBackend,
{
    // Relation text is a traversal into the target: its auth mode and
    // operation scopes and assurance apply as they do to the relation field itself.
    if let SearchAccess::Graphql(ctx) = access {
        T::authorize_search_relation_targets(ctx)?;
    }
    for source in search_source_policies::<T>() {
        let allowed = match (source, access) {
            (SearchSourcePolicy::Unresolved, _) => {
                return Err(
                    misconfigured("search source policy metadata could not be resolved")
                        .into_graphql_error(),
                );
            }
            (
                SearchSourcePolicy::Entity {
                    entity_name,
                    read_policy,
                },
                SearchAccess::Graphql(ctx),
            ) => {
                db.ensure_entity_access(
                    Some(ctx),
                    entity_name,
                    read_policy,
                    EntityAccessKind::Read,
                    EntityAccessSurface::GraphqlQuery,
                )
                .await
                .map_err(graphql_error_from_callback)?;
                true
            }
            (
                SearchSourcePolicy::Entity {
                    entity_name,
                    read_policy,
                },
                SearchAccess::Repository,
            ) => {
                db.ensure_entity_access(
                    None,
                    entity_name,
                    read_policy,
                    EntityAccessKind::Read,
                    EntityAccessSurface::Repository,
                )
                .await
                .map_err(graphql_error_from_callback)?;
                true
            }
            (
                SearchSourcePolicy::Field {
                    entity_name,
                    field_name,
                    policy_key,
                },
                SearchAccess::Graphql(ctx),
            ) => db
                .can_read_field(ctx, entity_name, field_name, policy_key, None)
                .await
                .map_err(graphql_error_from_callback)?,
            (
                SearchSourcePolicy::Field {
                    entity_name,
                    field_name,
                    policy_key,
                },
                SearchAccess::Repository,
            ) => {
                db.ensure_repository_readable_field(
                    None,
                    entity_name,
                    field_name,
                    policy_key,
                    None,
                )
                .await
                .map_err(OrmPublicError::into_graphql_error)?;
                true
            }
        };
        if !allowed {
            return Err(forbidden());
        }
    }
    Ok(())
}

/// Local field policies contributed by `T`'s own full-text search sources.
///
/// Includes local searchable fields, `search_json` fields, and `T`'s own
/// `search_relation` field policies so per-row checks pass `&hit.entity` only
/// for policies belonging to `T`.
pub(crate) fn local_search_source_field_policies<T>()
-> Result<Vec<(&'static str, Option<&'static str>)>, OrmPublicError>
where
    T: Entity + SearchableEntity,
{
    let Some(index) = T::search_index() else {
        return Ok(Vec::new());
    };
    let entity_name = T::entity_name();
    let mut fields = Vec::new();
    let mut push_unique = |field_name: &'static str, policy_key: Option<&'static str>| {
        let pair = (field_name, policy_key);
        if !fields.contains(&pair) {
            fields.push(pair);
        }
    };
    let local = index
        .fields
        .iter()
        .map(|field| (field.field_name, field.policy))
        .chain(
            index
                .json_paths
                .iter()
                .map(|path| (path.field_name, path.policy)),
        );
    for (rust_name, search_policy) in local {
        let field = T::repository_field_policies()
            .iter()
            .find(|field| field.rust_name == rust_name)
            .ok_or_else(|| misconfigured("search source policy metadata could not be resolved"))?;
        push_unique(field.api_name, field.read_policy);
        if search_policy.is_some() {
            push_unique(field.api_name, search_policy);
        }
    }
    if !index.relations.is_empty() {
        let relations = T::search_relation_source_policies()
            .ok_or_else(|| misconfigured("search source policy metadata could not be resolved"))?;
        let mut iter = relations.into_iter();
        for relation in index.relations {
            let mut saw_entity = false;
            for item in iter.by_ref() {
                match item {
                    SearchSourcePolicy::Field {
                        entity_name: source_entity,
                        field_name,
                        policy_key,
                    } if source_entity == entity_name => {
                        push_unique(field_name, policy_key);
                    }
                    SearchSourcePolicy::Entity { .. } => {
                        saw_entity = true;
                        break;
                    }
                    SearchSourcePolicy::Unresolved | SearchSourcePolicy::Field { .. } => {
                        return Err(misconfigured(
                            "search source policy metadata could not be resolved",
                        ));
                    }
                }
            }
            if !saw_entity {
                return Err(misconfigured(
                    "search source policy metadata could not be resolved",
                ));
            }
            for _ in 0..relation.fields.len() {
                match iter.next() {
                    Some(SearchSourcePolicy::Field { .. }) => {}
                    _ => {
                        return Err(misconfigured(
                            "search source policy metadata could not be resolved",
                        ));
                    }
                }
            }
        }
    }
    Ok(fields)
}

/// Local search source field policies of `T` that are not declared
/// row-independent by the installed [`FieldPolicy`].
pub(crate) fn row_dependent_local_search_source_field_policies<T, B>(
    db: &Database<B>,
) -> Result<Vec<(&'static str, Option<&'static str>)>, OrmPublicError>
where
    T: Entity + SearchableEntity,
    B: OrmBackend,
{
    if db.field_policy().is_none() {
        return Ok(Vec::new());
    }
    let entity_name = T::entity_name();
    Ok(local_search_source_field_policies::<T>()?
        .into_iter()
        .filter(|&(field_name, policy_key)| {
            !db.is_read_field_row_independent(entity_name, field_name, policy_key)
        })
        .collect())
}

/// Whether `T` declares any `search_relation` copied target field whose read
/// policy is not declared row-independent by the installed [`FieldPolicy`].
pub(crate) fn has_row_dependent_search_relation_sources<T, B>(
    db: &Database<B>,
) -> Result<bool, OrmPublicError>
where
    T: Entity + SearchableEntity,
    B: OrmBackend,
{
    if db.field_policy().is_none() {
        return Ok(false);
    }
    let Some(index) = T::search_index() else {
        return Ok(false);
    };
    if index.relations.is_empty() {
        return Ok(false);
    }
    let entity_name = T::entity_name();
    let relations = T::search_relation_source_policies()
        .ok_or_else(|| misconfigured("search source policy metadata could not be resolved"))?;
    let mut iter = relations.into_iter();
    for relation in index.relations {
        let mut saw_entity = false;
        for item in iter.by_ref() {
            match item {
                SearchSourcePolicy::Field {
                    entity_name: source_entity,
                    ..
                } if source_entity == entity_name => {}
                SearchSourcePolicy::Entity { .. } => {
                    saw_entity = true;
                    break;
                }
                SearchSourcePolicy::Unresolved | SearchSourcePolicy::Field { .. } => {
                    return Err(misconfigured(
                        "search source policy metadata could not be resolved",
                    ));
                }
            }
        }
        if !saw_entity {
            return Err(misconfigured(
                "search source policy metadata could not be resolved",
            ));
        }
        for _ in 0..relation.fields.len() {
            match iter.next() {
                Some(SearchSourcePolicy::Field {
                    entity_name: target_entity,
                    field_name,
                    policy_key,
                }) => {
                    if !db.is_read_field_row_independent(target_entity, field_name, policy_key) {
                        return Ok(true);
                    }
                }
                _ => {
                    return Err(misconfigured(
                        "search source policy metadata could not be resolved",
                    ));
                }
            }
        }
    }
    Ok(false)
}

/// Evaluate local search source field policies for one candidate GraphQL hit.
pub(crate) async fn authorize_hit_search_sources<T, B>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    fields: &[(&'static str, Option<&'static str>)],
    record: &T,
) -> async_graphql::Result<bool>
where
    T: Entity + Send + Sync + 'static,
    B: OrmBackend,
{
    for &(field_name, policy_key) in fields {
        let allowed = db
            .can_read_field(ctx, T::entity_name(), field_name, policy_key, Some(record))
            .await
            .map_err(graphql_error_from_callback)?;
        if !allowed {
            return Ok(false);
        }
    }
    Ok(true)
}

fn sql_value_relation_key_part_kind(
    value: &SqlValue,
) -> Option<crate::graphql::loaders::RelationKeyPartKind> {
    use crate::graphql::loaders::RelationKeyPartKind;
    match value.without_mssql_type() {
        SqlValue::String(_) => Some(RelationKeyPartKind::String),
        SqlValue::Uuid(_) => Some(RelationKeyPartKind::Uuid),
        SqlValue::Int(_) => Some(RelationKeyPartKind::Int),
        SqlValue::Float(_) => Some(RelationKeyPartKind::Float),
        SqlValue::Bool(_) => Some(RelationKeyPartKind::Bool),
        _ => None,
    }
}

fn search_relation_unique_alias(prefix: &str, index: usize, existing: &[&str]) -> String {
    let mut alias = format!("{prefix}{index}");
    while existing.iter().any(|column| {
        *column == alias || column.trim_matches(|ch| ch == '"' || ch == '[' || ch == ']') == alias
    }) {
        alias.push('_');
    }
    alias
}

fn search_relation_key_alias(index: usize, existing_columns: &[&str]) -> String {
    search_relation_unique_alias("__gom_search_rel_key_", index, existing_columns)
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct TargetPrimaryKey(Vec<String>);

struct TargetPrimaryKeyProjection {
    aliases: Vec<String>,
    projections: Vec<String>,
}

fn build_target_primary_key_projection<Target, B>(
    existing_aliases: &[&str],
) -> Option<TargetPrimaryKeyProjection>
where
    Target: Entity + DatabaseEntity,
    B: OrmBackend,
{
    use super::core::BackupValueKind;
    use crate::graphql::loaders::{RelationKeyPartKind, relation_key_projection};

    if Target::PRIMARY_KEYS.is_empty() {
        return None;
    }
    let mut aliases = Vec::with_capacity(Target::PRIMARY_KEYS.len());
    let mut projections = Vec::with_capacity(Target::PRIMARY_KEYS.len());
    let mut base_existing: Vec<&str> = Target::column_names().to_vec();
    base_existing.extend_from_slice(existing_aliases);
    for (index, pk_column) in Target::PRIMARY_KEYS.iter().enumerate() {
        let normalized_pk = B::DIALECT.quote_identifier_path(pk_column);
        let column_def = Target::columns()
            .iter()
            .find(|column| B::DIALECT.quote_identifier_path(column.name) == normalized_pk)?;
        // Never cache nullable primary-key columns so SQL NULLs can never
        // alias or collide across rows.
        if column_def.nullable {
            return None;
        }
        let rendered_pk = B::DIALECT.render_identifier_path(pk_column);
        let projected_expr = match column_def.logical_type {
            BackupValueKind::String | BackupValueKind::Uuid | BackupValueKind::Integer => {
                B::DIALECT.relation_key_cast(&rendered_pk)
            }
            BackupValueKind::Bool => {
                relation_key_projection(B::DIALECT, &rendered_pk, RelationKeyPartKind::Bool)
            }
            BackupValueKind::Bytes => match B::DIALECT {
                super::DatabaseBackend::Postgres => format!("encode({rendered_pk}, 'hex')"),
                super::DatabaseBackend::Mssql => {
                    format!("CONVERT(NVARCHAR(MAX), {rendered_pk}, 2)")
                }
                super::DatabaseBackend::Sqlite | super::DatabaseBackend::Mysql => {
                    format!("lower(hex({rendered_pk}))")
                }
            },
            // Disable PK caching for float, decimal, temporal, JSON, or
            // unknown primary-key types, whose text projections may merge
            // distinct keys on some backends. The projections above are not
            // injective for every stored row either: rows written outside the
            // ORM can share a cache key (a non-STRICT SQLite TEXT key holding
            // both 'a' and x'61' projects both as 'a'). The batch pass merges
            // its decisions into an entry deny-wins, so without concurrent
            // writes a shared key can only over-deny. A recheck row that the
            // batch pass never merged, such as a denied row inserted between
            // the two reads, can instead reuse a colliding allowed row's
            // decision. That needs both such a key collision from outside the
            // ORM and a concurrent write.
            _ => return None,
        };
        let mut existing_with_pk = base_existing.clone();
        existing_with_pk.extend(aliases.iter().map(String::as_str));
        let alias = search_relation_unique_alias("__gom_search_rel_pk_", index, &existing_with_pk);
        projections.push(format!("{projected_expr} AS {alias}"));
        aliases.push(alias);
    }
    Some(TargetPrimaryKeyProjection {
        aliases,
        projections,
    })
}

fn extract_target_primary_key<B: OrmBackend>(
    row: &B::Row,
    pk_aliases: &[String],
) -> async_graphql::Result<Option<TargetPrimaryKey>> {
    let mut parts = Vec::with_capacity(pk_aliases.len());
    for alias in pk_aliases {
        let Some(part) = B::try_get_optional_string(row, alias).map_err(graphql_error_from_sqlx)?
        else {
            return Ok(None);
        };
        parts.push(part);
    }
    Ok(Some(TargetPrimaryKey(parts)))
}

struct SearchRelationTargetAuth<'a, 'ctx, B: OrmBackend> {
    db: &'a Database<B>,
    ctx: Option<&'a async_graphql::Context<'ctx>>,
    auth: Option<&'a DbAuthContext>,
    per_key_sql: &'a str,
    pk_aliases: &'a [String],
    mssql_types: &'a [&'static str],
    target_entity_name: &'static str,
    row_dependent_fields: &'a [(&'static str, Option<&'static str>)],
}

async fn authorize_search_relation_target_rows_for_key<Target, B>(
    target_auth: &SearchRelationTargetAuth<'_, '_, B>,
    key_to_hits: &std::collections::HashMap<crate::graphql::loaders::RelationKey, Vec<usize>>,
    allowed_hits: &mut [bool],
    key: &crate::graphql::loaders::RelationKey,
    values: &[SqlValue],
    mut row_policy_cache: Option<&mut std::collections::HashMap<TargetPrimaryKey, bool>>,
) -> async_graphql::Result<()>
where
    Target: Entity + DatabaseEntity + FromSqlRow<B> + Send + Sync + 'static,
    B: OrmBackend,
{
    let binds = values
        .iter()
        .enumerate()
        .map(|(index, value)| {
            value
                .clone()
                .with_mssql_type(target_auth.mssql_types[index])
        })
        .collect::<Vec<_>>();
    let rows = B::fetch_rows_with_auth(
        target_auth.db.pool(),
        target_auth.per_key_sql,
        &binds,
        target_auth.auth,
    )
    .await
    .map_err(graphql_error_from_sqlx)?;
    target_auth
        .db
        .observe_read(target_auth.per_key_sql, rows.len());
    for row in rows {
        let row_pk = if row_policy_cache.is_some() && !target_auth.pk_aliases.is_empty() {
            extract_target_primary_key::<B>(&row, target_auth.pk_aliases)?
        } else {
            None
        };
        let row_allowed = if let (Some(cache), Some(pk)) =
            (row_policy_cache.as_deref(), row_pk.as_ref())
            && let Some(&cached_allowed) = cache.get(pk)
        {
            cached_allowed
        } else {
            let target = Target::from_row(&row).map_err(graphql_error_from_sqlx)?;
            let evaluated = evaluate_search_relation_target_row(
                target_auth.db,
                target_auth.ctx,
                target_auth.target_entity_name,
                target_auth.row_dependent_fields,
                &target,
            )
            .await?;
            if let (Some(cache), Some(pk)) = (row_policy_cache.as_deref_mut(), row_pk) {
                // Monotonic deny-wins update: a denied decision for a target
                // primary key can never be overwritten with an allow.
                cache
                    .entry(pk)
                    .and_modify(|cached_allowed| *cached_allowed &= evaluated)
                    .or_insert(evaluated);
            }
            evaluated
        };
        if !row_allowed {
            if let Some(hit_indices) = key_to_hits.get(key) {
                for &hit_index in hit_indices {
                    allowed_hits[hit_index] = false;
                }
            }
            break;
        }
    }
    Ok(())
}

async fn evaluate_search_relation_target_row<Target, B>(
    db: &Database<B>,
    ctx: Option<&async_graphql::Context<'_>>,
    target_entity_name: &'static str,
    row_dependent_fields: &[(&'static str, Option<&'static str>)],
    target: &Target,
) -> async_graphql::Result<bool>
where
    Target: Entity + DatabaseEntity + Send + Sync + 'static,
    B: OrmBackend,
{
    for &(field_name, policy_key) in row_dependent_fields {
        match ctx {
            Some(ctx) => {
                let allowed = db
                    .can_read_field(
                        ctx,
                        target_entity_name,
                        field_name,
                        policy_key,
                        Some(target),
                    )
                    .await
                    .map_err(graphql_error_from_callback)?;
                if !allowed {
                    return Ok(false);
                }
            }
            None => {
                db.ensure_repository_readable_field(
                    None,
                    target_entity_name,
                    field_name,
                    policy_key,
                    target.repository_policy_record().or(Some(target)),
                )
                .await
                .map_err(OrmPublicError::into_graphql_error)?;
            }
        }
    }
    Ok(true)
}

/// Load target rows matching one `search_relation` join key and evaluate
/// non-row-independent copied field policies against each target record.
#[doc(hidden)]
pub async fn authorize_search_relation_target_rows<Target, B>(
    db: &Database<B>,
    ctx: Option<&async_graphql::Context<'_>>,
    auth: Option<&DbAuthContext>,
    target_columns: &[&str],
    source_values: &[SqlValue],
    copied_rust_fields: &[&str],
) -> async_graphql::Result<bool>
where
    Target: Entity + DatabaseEntity + FromSqlRow<B> + Send + Sync + 'static,
    B: OrmBackend,
{
    let mut allowed = [true];
    let batch = [Some(source_values.to_vec())];
    authorize_search_relation_target_rows_batch::<Target, B>(
        db,
        ctx,
        auth,
        target_columns,
        &batch,
        copied_rust_fields,
        &mut allowed,
    )
    .await?;
    Ok(allowed[0])
}

/// Batch-load target rows for one `search_relation` across a candidate batch
/// and evaluate non-row-independent copied field policies against each matched
/// target record.
///
/// Runs one observed `WHERE key IN (…)` (or composite disjunction) read per
/// backend-bind-bounded chunk per relation per candidate batch. When every
/// returned target row in a chunk is allowed, no further queries run for that
/// chunk (even when projected keys differ byte-for-byte from chunk keys under a
/// case-insensitive, padded, or custom collation). When a chunk contains a
/// denied row, each remaining not-yet-denied key in that chunk is re-checked
/// with a per-key `WHERE key = ?` query so the database's own equality decides
/// attribution, reusing the chunk-local field-policy decisions cached by target
/// primary key so rows already evaluated in the batch are not re-evaluated.
#[doc(hidden)]
pub async fn authorize_search_relation_target_rows_batch<Target, B>(
    db: &Database<B>,
    ctx: Option<&async_graphql::Context<'_>>,
    auth: Option<&DbAuthContext>,
    target_columns: &[&str],
    hit_source_values: &[Option<Vec<SqlValue>>],
    copied_rust_fields: &[&str],
    allowed_hits: &mut [bool],
) -> async_graphql::Result<()>
where
    Target: Entity + DatabaseEntity + FromSqlRow<B> + Send + Sync + 'static,
    B: OrmBackend,
{
    use crate::graphql::loaders::{RelationKey, relation_key_projection};
    use std::collections::{HashMap, HashSet};

    if hit_source_values.len() != allowed_hits.len() {
        return Err(misconfigured("search_relation batch length mismatch").into_graphql_error());
    }
    if db.field_policy().is_none() || copied_rust_fields.is_empty() {
        return Ok(());
    }
    if target_columns.is_empty() {
        return Err(
            misconfigured("search_relation key metadata does not match target columns")
                .into_graphql_error(),
        );
    }
    for values in hit_source_values.iter().flatten() {
        if values.len() != target_columns.len() {
            return Err(misconfigured(
                "search_relation key metadata does not match target columns",
            )
            .into_graphql_error());
        }
    }
    let target_entity_name = Target::entity_name();
    let mut row_dependent_fields = Vec::new();
    for &rust_name in copied_rust_fields {
        let field = Target::repository_field_policies()
            .iter()
            .find(|field| field.rust_name == rust_name)
            .ok_or_else(|| {
                misconfigured("search_relation target field policy metadata could not be resolved")
                    .into_graphql_error()
            })?;
        if !db.is_read_field_row_independent(target_entity_name, field.api_name, field.read_policy)
        {
            let pair = (field.api_name, field.read_policy);
            if !row_dependent_fields.contains(&pair) {
                row_dependent_fields.push(pair);
            }
        }
    }
    if row_dependent_fields.is_empty() {
        return Ok(());
    }

    let mut key_to_hits: HashMap<RelationKey, Vec<usize>> = HashMap::new();
    let mut unique_keys: Vec<(RelationKey, Vec<SqlValue>)> = Vec::new();
    for (hit_index, (source_values, &still_allowed)) in hit_source_values
        .iter()
        .zip(allowed_hits.iter())
        .enumerate()
    {
        if !still_allowed {
            continue;
        }
        let Some(values) = source_values else {
            continue;
        };
        let key = RelationKey::from_sql_values(values);
        if let Some(indices) = key_to_hits.get_mut(&key) {
            indices.push(hit_index);
        } else {
            key_to_hits.insert(key.clone(), vec![hit_index]);
            unique_keys.push((key, values.clone()));
        }
    }
    if unique_keys.is_empty() {
        return Ok(());
    }

    let columns = Target::column_names().join(", ");
    let table = B::DIALECT.render_identifier_path(Target::TABLE_NAME);
    let rendered_target_cols = target_columns
        .iter()
        .map(|column| B::DIALECT.render_identifier_path(column))
        .collect::<Vec<_>>();
    let mssql_types = target_columns
        .iter()
        .map(|column| {
            if B::DIALECT == super::DatabaseBackend::Mssql {
                super::query::mssql_parameter_type::<Target>(column).unwrap_or("")
            } else {
                ""
            }
        })
        .collect::<Vec<_>>();

    let batch_kinds = unique_keys
        .first()
        .and_then(|(_, values)| {
            values
                .iter()
                .map(sql_value_relation_key_part_kind)
                .collect::<Option<Vec<_>>>()
        })
        .filter(|kinds| {
            unique_keys.iter().all(|(_, values)| {
                values
                    .iter()
                    .map(sql_value_relation_key_part_kind)
                    .eq(kinds.iter().copied().map(Some))
            })
        });

    let per_key_predicates = rendered_target_cols
        .iter()
        .enumerate()
        .map(|(index, column)| format!("{column} = {}", B::DIALECT.placeholder(index + 1)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let per_key_sql = format!("SELECT {columns} FROM {table} WHERE {per_key_predicates}");

    if let Some(kinds) = batch_kinds {
        let key_aliases = (0..target_columns.len())
            .map(|index| search_relation_key_alias(index, Target::column_names()))
            .collect::<Vec<_>>();
        let key_projections = rendered_target_cols
            .iter()
            .zip(&kinds)
            .zip(&key_aliases)
            .map(|((column, kind), alias)| {
                format!(
                    "{} AS {alias}",
                    relation_key_projection(B::DIALECT, column, *kind)
                )
            })
            .collect::<Vec<_>>();
        let key_alias_refs = key_aliases.iter().map(String::as_str).collect::<Vec<_>>();
        // Only GraphQL (`ctx.is_some()`) chunks can trigger per-key rechecks:
        // repository reads (`ctx.is_none()`) abort immediately with an error on
        // the first denied row, so they never consult a recheck cache.
        let pk_projection = if ctx.is_some() {
            build_target_primary_key_projection::<Target, B>(&key_alias_refs)
        } else {
            None
        };
        let select_list = if let Some(pk_proj) = &pk_projection {
            format!(
                "{columns}, {}, {}",
                key_projections.join(", "),
                pk_proj.projections.join(", ")
            )
        } else {
            format!("{columns}, {}", key_projections.join(", "))
        };
        let recheck_per_key_sql = if let Some(pk_proj) = &pk_projection {
            format!(
                "SELECT {columns}, {} FROM {table} WHERE {per_key_predicates}",
                pk_proj.projections.join(", ")
            )
        } else {
            per_key_sql.clone()
        };
        let recheck_target_auth = SearchRelationTargetAuth {
            db,
            ctx,
            auth,
            per_key_sql: &recheck_per_key_sql,
            pk_aliases: pk_projection
                .as_ref()
                .map_or(&[][..], |pk_proj| pk_proj.aliases.as_slice()),
            mssql_types: &mssql_types,
            target_entity_name,
            row_dependent_fields: &row_dependent_fields,
        };
        let max_keys_per_chunk =
            (SqlDialect::max_statement_binds(&B::DIALECT) / target_columns.len()).max(1);

        for chunk in unique_keys.chunks(max_keys_per_chunk) {
            let mut binds = Vec::with_capacity(chunk.len() * target_columns.len());
            let where_clause = if target_columns.len() == 1 {
                let placeholders = (1..=chunk.len())
                    .map(|index| B::DIALECT.placeholder(index))
                    .collect::<Vec<_>>()
                    .join(", ");
                for (_, values) in chunk {
                    binds.push(values[0].clone().with_mssql_type(mssql_types[0]));
                }
                format!("{} IN ({placeholders})", rendered_target_cols[0])
            } else {
                let mut next_param = 1usize;
                chunk
                    .iter()
                    .map(|(_, values)| {
                        let predicates = rendered_target_cols
                            .iter()
                            .enumerate()
                            .map(|(col_index, column)| {
                                let placeholder = B::DIALECT.placeholder(next_param);
                                next_param += 1;
                                binds.push(
                                    values[col_index]
                                        .clone()
                                        .with_mssql_type(mssql_types[col_index]),
                                );
                                format!("{column} = {placeholder}")
                            })
                            .collect::<Vec<_>>()
                            .join(" AND ");
                        format!("({predicates})")
                    })
                    .collect::<Vec<_>>()
                    .join(" OR ")
            };
            let sql = format!("SELECT {select_list} FROM {table} WHERE {where_clause}");
            let rows = B::fetch_rows_with_auth(db.pool(), &sql, &binds, auth)
                .await
                .map_err(graphql_error_from_sqlx)?;
            db.observe_read(&sql, rows.len());

            let chunk_keys: HashSet<&RelationKey> = chunk.iter().map(|(key, _)| key).collect();
            let mut denied_chunk_keys: HashSet<RelationKey> = HashSet::new();
            // Chunk-local cache of field-policy decisions keyed by target
            // primary key. Allocated per chunk within one call (one `ctx`,
            // principal, request, `auth`, `Target`, and `row_dependent_fields`),
            // so it can never cross principals or requests.
            //
            // The batch read and the later per-key rechecks are separate
            // statements, so under concurrent writes the cache can combine
            // their snapshots: a recheck row whose primary key is cached keeps
            // the decision made on the version the batch read. The per-key
            // checks that preceded batching were not atomic across keys either.
            let mut row_policy_cache: HashMap<TargetPrimaryKey, bool> = HashMap::new();
            let mut needs_per_key_recheck = false;

            for row in rows {
                let mut parts = Vec::with_capacity(key_aliases.len());
                for alias in &key_aliases {
                    parts.push(B::try_get_string(&row, alias).map_err(graphql_error_from_sqlx)?);
                }
                let row_key = RelationKey::from_projected_parts(parts, &kinds);
                let exact_match = chunk_keys.contains(&row_key);
                if ctx.is_some() && exact_match && denied_chunk_keys.contains(&row_key) {
                    continue;
                }
                let row_pk = if let Some(pk_proj) = &pk_projection {
                    extract_target_primary_key::<B>(&row, &pk_proj.aliases)?
                } else {
                    None
                };
                let target = Target::from_row(&row).map_err(graphql_error_from_sqlx)?;
                let row_allowed = evaluate_search_relation_target_row(
                    db,
                    ctx,
                    target_entity_name,
                    &row_dependent_fields,
                    &target,
                )
                .await?;
                if let Some(pk) = row_pk {
                    // Always evaluate every row in the batch pass and merge
                    // with monotonic deny-wins (`&=`), so a denied decision can
                    // never be turned into an allow even on duplicate keys.
                    row_policy_cache
                        .entry(pk)
                        .and_modify(|cached_allowed| *cached_allowed &= row_allowed)
                        .or_insert(row_allowed);
                }
                if !row_allowed {
                    // Soundness of setting `needs_per_key_recheck` ONLY on a
                    // denied row (and NOT on an allowed non-exact row):
                    //
                    // Let `=_DB` be the database's own equality under the
                    // target column's collation and type, `K` the keys in this
                    // chunk, and `R` the rows returned by the batched query.
                    // On SQLite (`a IN (x, y)` ≡ `a = +x OR a = +y`, applying
                    // `a`'s collation), SQL Server (`IN` expands to an OR of
                    // `=`, where the column's implicit collation wins), and
                    // PostgreSQL (`ScalarArrayOp` over the same `=` operator
                    // and bind types, where column collation wins, including
                    // citext and ICU), as well as composite `(c1 = ? AND ...)
                    // OR ...`, the batched query has no DISTINCT and no LIMIT
                    // and runs under the same `auth` context. Therefore `R` is
                    // exactly `⋃_{k ∈ K} { t : t.key =_DB k }`.
                    //
                    // Pre-batching denies `k ∈ K` iff some denied `t` has
                    // `t.key =_DB k`.
                    // 1. If no row in `R` is denied, every row DB-equal to any
                    //    `k ∈ K` is in `R` and is allowed—even when a row's
                    //    projected key bytes differ from `k` (e.g. mixed-case
                    //    keys under a case-insensitive collation, or SQL Server
                    //    `NCHAR(n)` padding kept by `CAST(... AS NVARCHAR(MAX))`)
                    //    or when `IN` returns one row matching multiple chunk
                    //    keys. A per-key recheck over `K` can only inspect
                    //    subsets of `R` and can never deny any key in `K`.
                    // 2. If any row in `R` is denied, setting
                    //    `needs_per_key_recheck = true` here ensures every
                    //    chunk key not already denied by exact match is
                    //    re-checked with `WHERE key = ?` so the database's own
                    //    equality attributes the denial identically to
                    //    pre-batching.
                    needs_per_key_recheck = true;
                    if exact_match {
                        if let Some(hit_indices) = key_to_hits.get(&row_key) {
                            for &hit_index in hit_indices {
                                allowed_hits[hit_index] = false;
                            }
                        }
                        denied_chunk_keys.insert(row_key);
                    }
                }
            }

            if needs_per_key_recheck {
                // Re-check every remaining not-yet-denied key in this chunk
                // using the database's own `WHERE key = ?` equality so any
                // collation- or type-equated keys match pre-batching behavior,
                // reusing `row_policy_cache` to avoid re-evaluating rows
                // already evaluated in this chunk's batch query.
                for (chunk_key, values) in chunk {
                    if denied_chunk_keys.contains(chunk_key) {
                        continue;
                    }
                    authorize_search_relation_target_rows_for_key::<Target, B>(
                        &recheck_target_auth,
                        &key_to_hits,
                        allowed_hits,
                        chunk_key,
                        values,
                        Some(&mut row_policy_cache),
                    )
                    .await?;
                }
            }
        }
        return Ok(());
    }

    let fallback_target_auth = SearchRelationTargetAuth {
        db,
        ctx,
        auth,
        per_key_sql: &per_key_sql,
        pk_aliases: &[],
        mssql_types: &mssql_types,
        target_entity_name,
        row_dependent_fields: &row_dependent_fields,
    };
    for (key, values) in &unique_keys {
        authorize_search_relation_target_rows_for_key::<Target, B>(
            &fallback_target_auth,
            &key_to_hits,
            allowed_hits,
            key,
            values,
            None,
        )
        .await?;
    }
    Ok(())
}

/// Repository form of [`authorize_search_sources`].
pub(crate) async fn authorize_repository_search_sources<T, B>(db: &Database<B>) -> crate::Result<()>
where
    T: Entity + SearchableEntity,
    B: OrmBackend,
{
    authorize_search_sources::<T, B>(db, SearchAccess::Repository)
        .await
        .map_err(sqlx_error_from_graphql)
}

/// Request authorization required to traverse a relation into this entity.
///
/// `GraphQLEntity` and `RepositoryEntity` implement this from the entity's
/// `auth` mode and its `operation_authorization` declarations: a to-many traversal requires the
/// `list` category and a to-one traversal the `single_read` category. A
/// category declared with scope templates cannot be bound during traversal
/// and refuses it. For generated query roots, traversal also enforces operation
/// assurance after auth and scopes.
#[doc(hidden)]
pub trait RelationTraversalAuthorization {
    fn authorize_relation_traversal(
        ctx: &async_graphql::Context<'_>,
        multiple: bool,
    ) -> async_graphql::Result<()>;
}

/// Enforce the target entity's auth mode, operation scopes and assurance for
/// one relation traversal.
#[doc(hidden)]
pub fn authorize_relation_target<T>(
    ctx: &async_graphql::Context<'_>,
    multiple: bool,
) -> async_graphql::Result<()>
where
    T: RelationTraversalAuthorization,
{
    T::authorize_relation_traversal(ctx, multiple)
}
