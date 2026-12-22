//! Shared body of the generated relation resolvers.
//!
//! `GraphQLRelations` used to emit this sequence into every relation field, so
//! the host compiled one copy per relation. It is written once here and is
//! generic over the relation's target only: hosts compile one copy per target
//! entity. The order of the checks is part of the contract, because it decides
//! which refusal a caller sees and what runs before a policy does.
//!
//! The steps that name items of the host crate stay in the generated resolver:
//! input validation, the source entity's resolver authentication, the
//! relation's source condition, preparing the target's filter and order
//! inputs, and reading the source key. Everything from the database lookup to
//! the target's field policies is here.
//!
//! [`AuthorizedRelation`] can only be made by [`AuthorizedRelation::authorize`],
//! and only its methods read related rows.

use std::any::Any;
use std::marker::PhantomData;

use async_graphql::Context;
use async_graphql::dataloader::DataLoader;

use super::errors::{
    OrmErrorCode, OrmPublicError, graphql_error_from_loader, graphql_error_from_sqlx,
};
use super::loaders::{
    CompositeRelationQueryKey, IsolatedLoad, RelationKey, RelationKeyPartKind, RelationLoadResult,
    RelationLoader, RelationTarget, SelectedRelationQueryKey, authorize_relation_fields,
    isolated_load_result, relation_authorization_error, scan_authorized_relation,
    with_relation_visibility,
};
use super::orm::{
    DatabaseFilter, DatabaseOrderBy, DatabaseRls, DbAuthContext, Entity, EntityAccessKind,
    EntityAccessSurface, EntityQuery, FilterExpression, OrmBackend, PageInput, ReadVisibility,
    RelationReadScope, RelationTraversalAuthorization, SqlValue, authorize_read_arguments,
    authorize_relation_target,
};
use super::pagination::{ConnectionSelection, PageInfo, encode_cursor};
use crate::db::Database;

/// What a generated relation field declares, fixed at expansion.
pub struct GeneratedRelation {
    /// Type name of the entity declaring the relation.
    pub source: &'static str,
    /// Read policy key of that entity.
    pub source_read_policy: Option<&'static str>,
    /// GraphQL name of the relation field.
    pub name: &'static str,
    /// Rust name of the relation field.
    pub rust_name: &'static str,
    /// Read policy key of the relation field.
    pub read_policy: Option<&'static str>,
    /// Whether this is a to-many relation. It selects the target's list or
    /// single-record scopes, and which load method may follow.
    pub multiple: bool,
    /// Batch identity, `Entity::field`.
    pub loader_identity: &'static str,
    /// Rendered target columns, in key order.
    pub key_columns: &'static [&'static str],
    /// Declared kinds of the source key parts, in the same order.
    pub key_kinds: &'static [RelationKeyPartKind],
    /// Whether batched rows are associated by the database's own match.
    pub associate_by_match: bool,
}

impl GeneratedRelation {
    /// Refuse a load of the other form: it was authorized with the target's
    /// scopes for the declared one. Generated code never gets here.
    fn require_multiple(&self, multiple: bool) -> async_graphql::Result<()> {
        if self.multiple == multiple {
            return Ok(());
        }
        Err(
            OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                .with_internal(format!(
                    "relation {} was authorized as {} and loaded as the other form",
                    self.loader_identity,
                    if self.multiple { "to-many" } else { "to-one" },
                ))
                .into_graphql_error(),
        )
    }
}

/// Source key values of one relation, in key order.
#[derive(Default)]
pub struct RelationSourceKey {
    parts: Vec<String>,
    values: Vec<SqlValue>,
}

impl RelationSourceKey {
    /// Add one key value with the text it is batched under.
    pub fn push(&mut self, part: String, value: SqlValue) {
        self.parts.push(part);
        self.values.push(value);
    }
}

/// The relation's declared `target_where` condition: a rendered column and
/// the value it must equal.
pub type RelationTargetCondition = Option<(&'static str, SqlValue)>;

/// One relation of one source record, after entity-level authorization.
pub struct AuthorizedRelation<'a, T, B: OrmBackend> {
    relation: &'static GeneratedRelation,
    db: &'a Database<B>,
    auth: Option<DbAuthContext>,
    visibility: ReadVisibility,
    target: PhantomData<fn() -> T>,
}

impl<'a, T, B> AuthorizedRelation<'a, T, B>
where
    T: RelationTarget<B> + Entity + DatabaseRls + RelationTraversalAuthorization,
    B: OrmBackend,
{
    /// Ask everything that does not depend on a related row: the RLS request
    /// context, the relation field's read policy on the source record, the
    /// target's auth mode, scopes and assurance, its entity read policy, and
    /// its row and relation visibility.
    pub async fn authorize(
        ctx: &Context<'a>,
        relation: &'static GeneratedRelation,
        record: &(dyn Any + Send + Sync),
    ) -> async_graphql::Result<Self> {
        let db = crate::db::request_entity_database::<T, B>(ctx)?;
        super::orm::__ensure_entity_rls_request_context::<T, B>(ctx, T::entity_name())?;
        // The relation field's read decision is asked with its declared key
        // or `None`, as for every other generated field.
        db.ensure_readable_field(
            ctx,
            relation.source,
            relation.name,
            relation.read_policy,
            Some(record),
        )
        .await
        .map_err(relation_authorization_error)?;
        // Traversal enforces the target's own auth mode and operation scopes,
        // as its root read would.
        authorize_relation_target::<T>(ctx, relation.multiple)?;
        let auth = ctx.data_opt::<DbAuthContext>().cloned();
        db.ensure_entity_access(
            Some(ctx),
            T::entity_name(),
            T::metadata().read_policy,
            EntityAccessKind::Read,
            EntityAccessSurface::GraphqlRelation,
        )
        .await
        .map_err(relation_authorization_error)?;
        let visibility = db
            .relation_read_visibility::<T>(
                Some(ctx),
                RelationReadScope::__for_target::<T>(
                    relation.source,
                    relation.source_read_policy,
                    relation.name,
                    relation.rust_name,
                    relation.read_policy,
                    relation.multiple,
                    EntityAccessSurface::GraphqlRelation,
                ),
            )
            .await
            .map_err(relation_authorization_error)?;
        Ok(Self {
            relation,
            db,
            auth,
            visibility,
            target: PhantomData,
        })
    }

    /// Load the related row of a to-one relation. `None` for a source key with
    /// a null part, no matching row, or a row the residual policy hides.
    pub async fn load_one(
        self,
        ctx: &Context<'_>,
        key: Option<RelationSourceKey>,
        target_condition: RelationTargetCondition,
    ) -> async_graphql::Result<Option<T>> {
        self.relation.require_multiple(false)?;
        let Some(key) = key else {
            return Ok(None);
        };
        let result = if let Some(loader) = ctx.data_opt::<DataLoader<RelationLoader<T, B>>>() {
            let key = self.query_key(
                key,
                [None, None, None],
                target_filter(target_condition),
                Vec::new(),
                None,
            );
            isolated_load_result(
                loader
                    .load_one(IsolatedLoad(with_relation_visibility::<T, B>(
                        key,
                        &self.visibility,
                    )?))
                    .await,
            )
            .map_err(graphql_error_from_loader)?
            .and_then(|mut result| result.entities.drain(..).next())
        } else {
            self.query(key, target_condition)
                .with_read_visibility(&self.visibility)?
                .fetch_one_with_auth(self.db, self.auth.as_ref())
                .await
                .map_err(graphql_error_from_sqlx)?
        };

        let Some(row) = result else {
            return Ok(None);
        };
        if self.visibility.requires_residual_checks()
            && !self
                .db
                .can_read_row(
                    Some(ctx),
                    T::entity_name(),
                    T::metadata().read_policy,
                    EntityAccessSurface::GraphqlRelation,
                    &row,
                )
                .await
                .map_err(relation_authorization_error)?
        {
            return Ok(None);
        }
        authorize_relation_fields(self.db, ctx, std::slice::from_ref(&row), false).await?;
        Ok(Some(row))
    }

    /// Load one page of a to-many relation. The filter and order are already
    /// prepared and validated. An empty page for a source key with a null part.
    pub async fn load_many<F, O>(
        self,
        ctx: &Context<'_>,
        key: Option<RelationSourceKey>,
        target_condition: RelationTargetCondition,
        filter: Option<F>,
        order: Option<O>,
        page: Option<PageInput>,
    ) -> async_graphql::Result<RelationPage<T>>
    where
        F: DatabaseFilter + Send + Sync,
        O: DatabaseOrderBy + Send + Sync,
    {
        self.relation.require_multiple(true)?;
        // Filtering and ordering reveal the target fields they name: each
        // needs the target's field read authority.
        authorize_read_arguments::<T, B, _, _>(self.db, ctx, filter.as_ref(), order.as_slice())
            .await?;
        let Some(key) = key else {
            return Ok(RelationPage::empty());
        };

        let can_batch = !self.visibility.requires_residual_checks()
            && order.as_ref().is_none_or(|order| !order.requires_context());
        let loaded = if let Some(loader) = ctx
            .data_opt::<DataLoader<RelationLoader<T, B>>>()
            .filter(|_| can_batch)
        {
            let page = self
                .db
                .client_pagination_config()
                .resolve_client_page(page.as_ref(), true)
                .map_err(|error| error.into_graphql_error())?;
            let pagination = (page.limit.is_some() || page.offset > 0).then(|| page.clone());
            let sort = order
                .as_ref()
                .map(|order| order.to_sort_expression_with_context(ctx))
                .transpose()?
                .flatten();
            let supplied = filter
                .as_ref()
                .and_then(|filter| filter.to_filter_expression());
            let signatures = [
                supplied.as_ref().map(|filter| format!("{filter:?}")),
                sort.as_ref().map(|sort| format!("{sort:?}")),
                pagination
                    .as_ref()
                    .map(|page| format!("limit={:?};offset={}", page.limit, page.offset)),
            ];
            let filter = match (target_filter(target_condition), supplied) {
                (Some(fixed), Some(supplied)) => Some(FilterExpression::And(vec![fixed, supplied])),
                (Some(fixed), None) => Some(fixed),
                (None, supplied) => supplied,
            };
            let key = self.query_key(
                key,
                signatures,
                filter,
                sort.into_iter().collect(),
                pagination,
            );
            // Loaded with its own outcome: another caller's failing group in
            // the same batch does not fail this one.
            isolated_load_result(
                loader
                    .load_one(IsolatedLoad(SelectedRelationQueryKey::__generated(
                        with_relation_visibility::<T, B>(key, &self.visibility)?,
                        ConnectionSelection::from_context(ctx),
                    )))
                    .await,
            )
            .map_err(graphql_error_from_loader)?
            .unwrap_or(RelationLoadResult {
                entities: Vec::new(),
                total_count: 0,
                has_next_page: false,
                has_previous_page: false,
                offset: 0,
            })
        } else {
            let mut query = self.query(key, target_condition);
            if let Some(filter) = &filter {
                query = query.filter(filter);
            }
            if let Some(order) = &order {
                query = query.order_by_with_context(order, ctx)?;
            }
            if query.order_clauses.is_empty() {
                query = query.default_order();
            }
            let page = self
                .db
                .client_pagination_config()
                .resolve_client_page(page.as_ref(), true)
                .map_err(|error| error.into_graphql_error())?;
            if page.limit.is_some() || page.offset > 0 {
                query = query.paginate(&PageInput {
                    limit: page.limit,
                    offset: Some(page.offset),
                });
            }
            if self.visibility.requires_residual_checks() {
                scan_authorized_relation(
                    self.db,
                    ctx,
                    query,
                    self.auth.as_ref(),
                    &self.visibility,
                    page,
                )
                .await?
            } else {
                let connection = query
                    .with_read_visibility(&self.visibility)?
                    .fetch_connection_selected_with_auth(
                        self.db,
                        self.auth.as_ref(),
                        ConnectionSelection::from_context(ctx),
                    )
                    .await
                    .map_err(graphql_error_from_sqlx)?;
                RelationLoadResult {
                    has_next_page: connection.page_info.has_next_page,
                    has_previous_page: connection.page_info.has_previous_page,
                    entities: connection.edges.into_iter().map(|edge| edge.node).collect(),
                    total_count: connection.page_info.total_count.unwrap_or(0),
                    offset: page.offset.max(0),
                }
            }
        };

        authorize_relation_fields(self.db, ctx, &loaded.entities, true).await?;
        Ok(RelationPage(loaded))
    }

    fn query_key(
        &self,
        key: RelationSourceKey,
        [filter_signature, order_signature, page_signature]: [Option<String>; 3],
        filter: Option<FilterExpression>,
        sorts: Vec<super::orm::SortExpression>,
        pagination: Option<super::orm::PaginationRequest>,
    ) -> CompositeRelationQueryKey {
        let relation = self.relation;
        let key = CompositeRelationQueryKey::__generated(
            relation.loader_identity,
            RelationKey::from_projected_parts(key.parts, relation.key_kinds),
            key.values,
            relation.key_columns.to_vec(),
            relation.key_kinds.to_vec(),
            filter_signature,
            order_signature,
            page_signature,
            filter,
            sorts,
            pagination,
            self.auth.clone(),
        );
        // Relations with a server-only key associate batched rows by the
        // database's match of the complete tuple, never by key text.
        if relation.associate_by_match {
            key.__associate_by_database_match()
        } else {
            key
        }
    }

    /// The direct query for one source key, without visibility.
    fn query(
        &self,
        key: RelationSourceKey,
        target_condition: RelationTargetCondition,
    ) -> EntityQuery<T, B> {
        let mut values = key.values;
        let mut columns = self.relation.key_columns.to_vec();
        if let Some((column, value)) = target_condition {
            columns.push(column);
            values.push(value);
        }
        let clause = columns
            .iter()
            .enumerate()
            .map(|(index, column)| format!("{column} = {}", B::placeholder(index + 1)))
            .collect::<Vec<_>>()
            .join(" AND ");
        EntityQuery::new().where_values(&clause, values)
    }
}

fn target_filter(condition: RelationTargetCondition) -> Option<FilterExpression> {
    condition.map(|(column, value)| {
        FilterExpression::trusted_fragment(format!("{column} = ?"), vec![value])
    })
}

/// One authorized page of a to-many relation.
pub struct RelationPage<T>(RelationLoadResult<T>);

impl<T> RelationPage<T> {
    /// The page of a relation that relates nothing for its source record.
    pub fn empty() -> Self {
        Self(RelationLoadResult {
            entities: Vec::new(),
            total_count: 0,
            has_next_page: false,
            has_previous_page: false,
            offset: 0,
        })
    }

    /// The edges and page info of the target's generated connection. `edge`
    /// builds its edge type from a cursor and a row.
    pub fn into_connection<E>(self, edge: fn(String, T) -> E) -> (Vec<E>, PageInfo) {
        let page = self.0;
        let cursor = |index: usize| encode_cursor(page.offset + index as i64);
        let count = page.entities.len();
        let page_info = PageInfo {
            has_next_page: page.has_next_page,
            has_previous_page: page.has_previous_page,
            start_cursor: (count > 0).then(|| cursor(0)),
            end_cursor: count.checked_sub(1).map(cursor),
            total_count: Some(page.total_count),
        };
        let edges = page
            .entities
            .into_iter()
            .enumerate()
            .map(|(index, node)| edge(cursor(index), node))
            .collect();
        (edges, page_info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relation_loads_only_in_its_declared_form() {
        for declared in [false, true] {
            let relation = GeneratedRelation {
                source: "Shelf",
                source_read_policy: None,
                name: "volumes",
                rust_name: "volumes",
                read_policy: None,
                multiple: declared,
                loader_identity: "Shelf::volumes",
                key_columns: &["shelf_id"],
                key_kinds: &[RelationKeyPartKind::String],
                associate_by_match: false,
            };
            assert!(relation.require_multiple(declared).is_ok());
            let error = relation.require_multiple(!declared).unwrap_err();
            let code = error.extensions.as_ref().and_then(|e| e.get("code"));
            assert_eq!(code, Some(&"AUTHORIZATION_MISCONFIGURED".into()));
        }
    }
}
