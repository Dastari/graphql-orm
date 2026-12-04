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

fn search_relation_key_alias(index: usize, existing_columns: &[&str]) -> String {
    let mut alias = format!("__gom_search_rel_key_{index}");
    while existing_columns.contains(&alias.as_str()) {
        alias.push('_');
    }
    alias
}

const MAX_REDUCED_KEY_FORMS: usize = 8;

/// Returns `true` iff every byte in `part` is printable ASCII (`0x20..=0x7E`).
///
/// Any non-printable-ASCII byte (accents, full-width forms, kana, ligatures,
/// locale-specific folds such as Turkish `İ`/`ı`, NUL, or other control
/// characters) marks a string key part as unstable so denial attribution fails
/// closed across arbitrary database collations.
fn is_stable_string_part(part: &str) -> bool {
    part.bytes().all(|byte| (0x20..=0x7E).contains(&byte))
}

fn strip_leading_zeros_in_digit_runs(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index].is_ascii_digit() {
            let start = index;
            while index < bytes.len() && bytes[index].is_ascii_digit() {
                index += 1;
            }
            let trimmed = input[start..index].trim_start_matches('0');
            if trimmed.is_empty() {
                out.push('0');
            } else {
                out.push_str(trimmed);
            }
        } else {
            out.push(bytes[index] as char);
            index += 1;
        }
    }
    out
}

fn filter_ascii_alnum_lowercase(input: &str) -> String {
    input
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|byte| byte.to_ascii_lowercase() as char)
        .collect()
}

/// Reduce a printable-ASCII string key part to its collation-invariant reduced
/// form(s), or return `None` if the part is unstable.
///
/// The primary reduced form ASCII-lowercases the input, keeps only `[a-z0-9]`
/// (covering padding and punctuation-ignoring collations such as ICU `shifted`),
/// and strips leading zeros from each digit run (covering numeric collations
/// such as ICU `kn=on`). When stripping leading zeros before removing
/// punctuation yields a second form (e.g. `2026-01-05` vs `2026-1-5`), both
/// forms are returned so either collation style matches.
fn reduce_stable_string_part(part: &str) -> Option<Vec<String>> {
    if !is_stable_string_part(part) {
        return None;
    }
    let after_filter = strip_leading_zeros_in_digit_runs(&filter_ascii_alnum_lowercase(part));
    let before_filter = strip_leading_zeros_in_digit_runs(&filter_ascii_alnum_lowercase(
        &strip_leading_zeros_in_digit_runs(part),
    ));
    if before_filter == after_filter {
        Some(vec![after_filter])
    } else {
        Some(vec![after_filter, before_filter])
    }
}

/// Classify a relation key as stable and compute its reduced form(s) for
/// fail-closed denial attribution under SQL `IN` / equality collations.
///
/// A key is stable iff every `String` part contains only printable ASCII
/// (`0x20..=0x7E`) and every typed non-string part (`Uuid`, `Int`, `Float`,
/// `Bool`) parses into its canonical form (with `NaN` treated as unstable).
/// Returns `None` for unstable keys so callers fail closed: an unstable denied
/// target row denies the whole chunk, while a stable denied target row denies
/// every chunk key sharing a reduced form plus every unstable chunk key.
fn reduced_relation_key_forms(
    key: &crate::graphql::loaders::RelationKey,
    kinds: &[crate::graphql::loaders::RelationKeyPartKind],
) -> Option<Vec<Vec<String>>> {
    use crate::graphql::loaders::RelationKeyPartKind;
    if key.parts().len() != kinds.len() {
        return None;
    }
    let mut forms: Vec<Vec<String>> = vec![Vec::with_capacity(kinds.len())];
    for (part, kind) in key.parts().iter().zip(kinds) {
        let part_forms = match kind {
            RelationKeyPartKind::String => reduce_stable_string_part(part)?,
            RelationKeyPartKind::Uuid => {
                let uuid = uuid::Uuid::parse_str(part.trim()).ok()?;
                vec![uuid.to_string()]
            }
            RelationKeyPartKind::Int => {
                let value = part.trim().parse::<i128>().ok()?;
                vec![value.to_string()]
            }
            RelationKeyPartKind::Float => {
                let value = part.trim().parse::<f64>().ok()?;
                if value.is_nan() {
                    return None;
                }
                let canonical = if value == 0.0 { 0.0 } else { value };
                vec![canonical.to_string()]
            }
            RelationKeyPartKind::Bool => {
                let canonical = match part.trim().to_ascii_lowercase().as_str() {
                    "true" | "1" => "true",
                    "false" | "0" => "false",
                    _ => return None,
                };
                vec![canonical.to_owned()]
            }
        };
        if part_forms.len() == 1 {
            let single = &part_forms[0];
            for form in &mut forms {
                form.push(single.clone());
            }
        } else {
            let expanded_len = forms.len().checked_mul(part_forms.len())?;
            if expanded_len > MAX_REDUCED_KEY_FORMS {
                return None;
            }
            let mut next = Vec::with_capacity(expanded_len);
            for existing in &forms {
                for candidate in &part_forms {
                    let mut combined = existing.clone();
                    combined.push(candidate.clone());
                    next.push(combined);
                }
            }
            forms = next;
        }
    }
    Some(forms)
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
/// backend-bind-bounded chunk per relation per candidate batch, groups rows by
/// projected relation key, and updates `allowed_hits` fail-closed.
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
        let select_list = format!("{columns}, {}", key_projections.join(", "));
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

            let mut reduced_to_chunk_keys: HashMap<Vec<String>, Vec<RelationKey>> =
                HashMap::with_capacity(chunk.len());
            let mut unstable_chunk_keys: Vec<RelationKey> = Vec::new();
            for (chunk_key, _) in chunk {
                if let Some(reduced_forms) = reduced_relation_key_forms(chunk_key, &kinds) {
                    for reduced in reduced_forms {
                        reduced_to_chunk_keys
                            .entry(reduced)
                            .or_default()
                            .push(chunk_key.clone());
                    }
                } else {
                    unstable_chunk_keys.push(chunk_key.clone());
                }
            }

            let mut denied_reduced_keys: HashSet<Vec<String>> = HashSet::new();
            let mut unstable_keys_denied = unstable_chunk_keys.is_empty();
            let mut chunk_fully_denied = false;
            for row in rows {
                if chunk_fully_denied && ctx.is_some() {
                    break;
                }
                let mut parts = Vec::with_capacity(key_aliases.len());
                for alias in &key_aliases {
                    parts.push(B::try_get_string(&row, alias).map_err(graphql_error_from_sqlx)?);
                }
                let row_key = RelationKey::from_projected_parts(parts, &kinds);
                let reduced_row_forms = reduced_relation_key_forms(&row_key, &kinds);
                if ctx.is_some()
                    && unstable_keys_denied
                    && let Some(forms) = reduced_row_forms.as_ref()
                    && forms.iter().all(|form| denied_reduced_keys.contains(form))
                {
                    continue;
                }
                let target = Target::from_row(&row).map_err(graphql_error_from_sqlx)?;
                if !evaluate_search_relation_target_row(
                    db,
                    ctx,
                    target_entity_name,
                    &row_dependent_fields,
                    &target,
                )
                .await?
                {
                    let mut matched_any = false;
                    if let Some(forms) = reduced_row_forms {
                        // A database `IN (...)` returns each denied target row
                        // once even when its collation equates that row with
                        // several chunk keys. For a stable (printable-ASCII /
                        // canonical typed) target key, deny every chunk key
                        // sharing a reduced form (covering case, padding,
                        // punctuation-ignoring, and numeric collations) AND
                        // every unstable chunk key (covering accent, width,
                        // kana, ligature, and ignorable-character folds such as
                        // SQL Server's default collation).
                        for form in &forms {
                            if let Some(matching_keys) = reduced_to_chunk_keys.get(form) {
                                matched_any = true;
                                for matched_key in matching_keys {
                                    if let Some(hit_indices) = key_to_hits.get(matched_key) {
                                        for &hit_index in hit_indices {
                                            allowed_hits[hit_index] = false;
                                        }
                                    }
                                }
                            }
                        }
                        if matched_any {
                            for form in forms {
                                denied_reduced_keys.insert(form);
                            }
                            if !unstable_keys_denied {
                                unstable_keys_denied = true;
                                for unstable_key in &unstable_chunk_keys {
                                    if let Some(hit_indices) = key_to_hits.get(unstable_key) {
                                        for &hit_index in hit_indices {
                                            allowed_hits[hit_index] = false;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if !matched_any {
                        // Fail closed across the whole chunk whenever the
                        // denied target row's projected key is unstable (non-
                        // printable ASCII or unparseable typed projection) or
                        // matches no chunk key even after reduction.
                        chunk_fully_denied = true;
                        for (chunk_key, _) in chunk {
                            if let Some(hit_indices) = key_to_hits.get(chunk_key) {
                                for &hit_index in hit_indices {
                                    allowed_hits[hit_index] = false;
                                }
                            }
                        }
                    }
                }
            }
        }
        return Ok(());
    }

    let predicates = rendered_target_cols
        .iter()
        .enumerate()
        .map(|(index, column)| format!("{column} = {}", B::DIALECT.placeholder(index + 1)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let sql = format!("SELECT {columns} FROM {table} WHERE {predicates}");
    for (key, values) in unique_keys {
        let binds = values
            .into_iter()
            .enumerate()
            .map(|(index, value)| value.with_mssql_type(mssql_types[index]))
            .collect::<Vec<_>>();
        let rows = B::fetch_rows_with_auth(db.pool(), &sql, &binds, auth)
            .await
            .map_err(graphql_error_from_sqlx)?;
        db.observe_read(&sql, rows.len());
        for row in rows {
            let target = Target::from_row(&row).map_err(graphql_error_from_sqlx)?;
            if !evaluate_search_relation_target_row(
                db,
                ctx,
                target_entity_name,
                &row_dependent_fields,
                &target,
            )
            .await?
            {
                if let Some(hit_indices) = key_to_hits.get(&key) {
                    for &hit_index in hit_indices {
                        allowed_hits[hit_index] = false;
                    }
                }
                break;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::{is_stable_string_part, reduced_relation_key_forms};
    use crate::graphql::loaders::{RelationKey, RelationKeyPartKind};
    use crate::graphql::orm::SqlValue;

    fn shares_reduced_form(
        left: &RelationKey,
        right: &RelationKey,
        kinds: &[RelationKeyPartKind],
    ) -> bool {
        let Some(left_forms) = reduced_relation_key_forms(left, kinds) else {
            return false;
        };
        let Some(right_forms) = reduced_relation_key_forms(right, kinds) else {
            return false;
        };
        left_forms
            .iter()
            .any(|form| right_forms.iter().any(|other| other == form))
    }

    #[test]
    fn is_stable_string_part_accepts_only_printable_ascii() {
        assert!(is_stable_string_part(""));
        assert!(is_stable_string_part(" "));
        assert!(is_stable_string_part("~"));
        assert!(is_stable_string_part(
            "abc-007_XYZ !\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"
        ));

        assert!(!is_stable_string_part("nul\0"));
        assert!(!is_stable_string_part("tab\t"));
        assert!(!is_stable_string_part("line\n"));
        assert!(!is_stable_string_part("unit\x1F"));
        assert!(!is_stable_string_part("del\x7F"));
        assert!(!is_stable_string_part("café"));
        assert!(!is_stable_string_part("straße "));
        assert!(!is_stable_string_part("ａｂｃ"));
        assert!(!is_stable_string_part("İstanbul"));
    }

    #[test]
    fn reduced_relation_key_forms_covers_case_padding_punctuation_numeric_and_unstable() {
        let string_kinds = [RelationKeyPartKind::String];
        let lower = RelationKey::from_sql_values(&[SqlValue::String("abc".to_owned())]);
        let upper = RelationKey::from_sql_values(&[SqlValue::String("ABC".to_owned())]);
        let padded = RelationKey::from_sql_values(&[SqlValue::String("Abc   ".to_owned())]);
        let leading = RelationKey::from_sql_values(&[SqlValue::String(" abc".to_owned())]);
        let punctuated = RelationKey::from_sql_values(&[SqlValue::String("a-b_c".to_owned())]);
        let other = RelationKey::from_sql_values(&[SqlValue::String("other".to_owned())]);

        assert_eq!(
            reduced_relation_key_forms(&lower, &string_kinds),
            Some(vec![vec!["abc".to_owned()]])
        );
        assert!(shares_reduced_form(&lower, &upper, &string_kinds));
        assert!(shares_reduced_form(&lower, &padded, &string_kinds));
        assert!(shares_reduced_form(&lower, &leading, &string_kinds));
        assert!(shares_reduced_form(&lower, &punctuated, &string_kinds));
        assert!(!shares_reduced_form(&lower, &other, &string_kinds));

        // Numeric leading-zero stripping per digit run preserves distinct numbers.
        let item_padded = RelationKey::from_sql_values(&[SqlValue::String("item-007".to_owned())]);
        let item_short = RelationKey::from_sql_values(&[SqlValue::String("ITEM_7".to_owned())]);
        let item_ten = RelationKey::from_sql_values(&[SqlValue::String("item-10".to_owned())]);
        let item_one = RelationKey::from_sql_values(&[SqlValue::String("item-1".to_owned())]);
        assert!(shares_reduced_form(
            &item_padded,
            &item_short,
            &string_kinds
        ));
        assert!(!shares_reduced_form(&item_ten, &item_one, &string_kinds));

        let all_zeros = RelationKey::from_sql_values(&[SqlValue::String("a000b".to_owned())]);
        let single_zero = RelationKey::from_sql_values(&[SqlValue::String("a0b".to_owned())]);
        let no_zero = RelationKey::from_sql_values(&[SqlValue::String("ab".to_owned())]);
        assert!(shares_reduced_form(&all_zeros, &single_zero, &string_kinds));
        assert!(!shares_reduced_form(&single_zero, &no_zero, &string_kinds));

        // Both punctuation-ignoring and numeric-only collations match separated digit runs.
        let iso_padded = RelationKey::from_sql_values(&[SqlValue::String("2026-01-05".to_owned())]);
        let iso_unpadded = RelationKey::from_sql_values(&[SqlValue::String("2026-1-5".to_owned())]);
        let iso_compact = RelationKey::from_sql_values(&[SqlValue::String("20260105".to_owned())]);
        let iso_other = RelationKey::from_sql_values(&[SqlValue::String("2026-01-06".to_owned())]);
        assert!(shares_reduced_form(
            &iso_padded,
            &iso_unpadded,
            &string_kinds
        ));
        assert!(shares_reduced_form(
            &iso_padded,
            &iso_compact,
            &string_kinds
        ));
        assert!(!shares_reduced_form(&iso_padded, &iso_other, &string_kinds));

        // Non-printable-ASCII keys are classified as unstable (`None`).
        for unstable in ["café", "straße ", "ＡＢＣ", "nul\0", "tab\t", "del\x7F"] {
            let key = RelationKey::from_sql_values(&[SqlValue::String(unstable.to_owned())]);
            assert_eq!(
                reduced_relation_key_forms(&key, &string_kinds),
                None,
                "expected {unstable:?} to be unstable"
            );
        }
    }

    #[test]
    fn reduced_relation_key_forms_handles_uuids_numbers_bools_and_composites() {
        let uuid_kinds = [RelationKeyPartKind::Uuid];
        let canonical = uuid::Uuid::parse_str("550e8400-029b-41d4-a716-446655440000").unwrap();
        let from_value = RelationKey::from_sql_values(&[SqlValue::Uuid(canonical)]);
        for variant in [
            "550e8400-029b-41d4-a716-446655440000",
            "550E8400-029B-41D4-A716-446655440000",
            "{550E8400-029B-41D4-A716-446655440000}",
            " {550E8400-029B-41D4-A716-446655440000} ",
            "550e8400029b41d4a716446655440000",
            "urn:uuid:550e8400-029b-41d4-a716-446655440000",
        ] {
            let projected =
                RelationKey::from_projected_parts(vec![variant.to_owned()], &uuid_kinds);
            assert_eq!(
                reduced_relation_key_forms(&projected, &uuid_kinds),
                reduced_relation_key_forms(&from_value, &uuid_kinds),
                "UUID variant {variant:?} should normalize to canonical form"
            );
        }
        let malformed_uuid =
            RelationKey::from_projected_parts(vec!["not-a-uuid".to_owned()], &uuid_kinds);
        assert_eq!(
            reduced_relation_key_forms(&malformed_uuid, &uuid_kinds),
            None
        );

        // UUID text forms stored in String columns also share a reduced form.
        let string_kinds = [RelationKeyPartKind::String];
        let str_hyphen = RelationKey::from_sql_values(&[SqlValue::String(
            "550e8400-029b-41d4-a716-446655440000".to_owned(),
        )]);
        let str_braced = RelationKey::from_sql_values(&[SqlValue::String(
            "{550E8400-029B-41D4-A716-446655440000}".to_owned(),
        )]);
        let str_simple = RelationKey::from_sql_values(&[SqlValue::String(
            "550e8400029b41d4a716446655440000".to_owned(),
        )]);
        assert!(shares_reduced_form(&str_hyphen, &str_braced, &string_kinds));
        assert!(shares_reduced_form(&str_hyphen, &str_simple, &string_kinds));

        // Signed zero canonicalization and NaN fail-closed handling for floats.
        let float_kinds = [RelationKeyPartKind::Float];
        let pos_zero = RelationKey::from_sql_values(&[SqlValue::Float(0.0)]);
        let neg_zero = RelationKey::from_sql_values(&[SqlValue::Float(-0.0)]);
        let nan = RelationKey::from_sql_values(&[SqlValue::Float(f64::NAN)]);
        assert_eq!(
            reduced_relation_key_forms(&pos_zero, &float_kinds),
            reduced_relation_key_forms(&neg_zero, &float_kinds)
        );
        assert_eq!(reduced_relation_key_forms(&nan, &float_kinds), None);

        // Int and Bool exact canonicalization.
        let int_kinds = [RelationKeyPartKind::Int];
        assert_eq!(
            reduced_relation_key_forms(
                &RelationKey::from_sql_values(&[SqlValue::Int(42)]),
                &int_kinds,
            ),
            Some(vec![vec!["42".to_owned()]])
        );
        let bool_kinds = [RelationKeyPartKind::Bool];
        assert_eq!(
            reduced_relation_key_forms(
                &RelationKey::from_projected_parts(vec!["1".to_owned()], &bool_kinds),
                &bool_kinds,
            ),
            reduced_relation_key_forms(
                &RelationKey::from_sql_values(&[SqlValue::Bool(true)]),
                &bool_kinds,
            )
        );

        // Composite key becomes unstable if any part is unstable.
        let composite_kinds = [RelationKeyPartKind::Int, RelationKeyPartKind::String];
        let stable_composite =
            RelationKey::from_sql_values(&[SqlValue::Int(7), SqlValue::String("Abc".to_owned())]);
        let unstable_composite =
            RelationKey::from_sql_values(&[SqlValue::Int(7), SqlValue::String("café".to_owned())]);
        assert_eq!(
            reduced_relation_key_forms(&stable_composite, &composite_kinds),
            Some(vec![vec!["7".to_owned(), "abc".to_owned()]])
        );
        assert_eq!(
            reduced_relation_key_forms(&unstable_composite, &composite_kinds),
            None
        );
    }
}
