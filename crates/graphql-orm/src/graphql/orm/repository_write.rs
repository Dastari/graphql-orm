//! Hoisted repository write and key-read state machines (#677).
//!
//! Generated entities implement [`GeneratedSingleKeyRepository`] with thin,
//! synchronous per-entity accessors and delegate their repository write methods
//! to the generic functions here instead of expanding a fresh copy of each
//! multi-step async state machine per entity.

use super::{
    __GeneratedWriteRequestAuthority, __apply_bulk_update_fields, __apply_bulk_update_omissions,
    __apply_repository_create_fields, __apply_repository_update_fields, BoundedMutationOutcome,
    ChangeAction, DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseRls, DbAuthContext,
    Entity, EntityAccessKind, EntityAccessSurface, EntityQuery, EntityState, FindQuery, FromSqlRow,
    FuzzyMatcher, GeneratedCreateField, GeneratedUpdateField, GeneratedWriteConfig,
    GeneratedWriteEntity, MutationContext, MutationEvent, MutationLimit, MutationPhase, OrmBackend,
    PoolProvider, SqlDialect, SqlValue, TransactionMode, WriteBackend, WriteInputContext,
    bulk_write_targets, mutation_changes, similar_search_candidate_limit,
    with_repository_read_visibility,
};
use crate::db::Database;
use crate::graphql::errors::{
    MutationOutcomeTracker, OrmErrorCode, OrmPublicError, sqlx_error_from_graphql,
    sqlx_error_from_public,
};
use std::any::Any;
use std::collections::HashSet;
use std::future::Future;

fn runtime_error(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

/// Entity-specific accessors for a single-primary-key writable repository.
#[doc(hidden)]
pub trait GeneratedSingleKeyRepository:
    Entity
    + DatabaseEntity
    + DatabaseRls
    + GeneratedWriteConfig<Backend = Self::RepoBackend>
    + Clone
    + Send
    + Sync
    + 'static
where
    Self::RepoBackend: WriteBackend,
{
    type RepoBackend: WriteBackend;
    type Id: Clone + Send + Sync + 'static;
    type CreateInput: Send + Sync + 'static;
    type UpdateInput: Clone + Send + Sync + 'static;
    type WhereInput: DatabaseFilter + Clone + Send + Sync + 'static;

    const __GOM_ENTITY_NAME: &'static str;
    const __GOM_TABLE_NAME: &'static str;
    const __GOM_SQL_TABLE_NAME: &'static str;
    const __GOM_INSERT_SQL: &'static str;
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
    const __GOM_WRITE_READ_LOCK_SUFFIX: &'static str;
    const __GOM_UPSERT_READ_LOCK_HINT: &'static str;
    const __GOM_HAS_NOTIFY_HANDLER: bool;
    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_UPDATE_FIELDS: &'static [GeneratedUpdateField<Self::UpdateInput>];

    fn __gom_pk_ref(&self) -> &Self::Id;

    fn __gom_bind_id(id: &Self::Id) -> SqlValue;

    fn __gom_id_string(id: &Self::Id) -> String;

    fn __gom_capture_state(&self) -> crate::Result<EntityState>;

    fn __gom_prepare_insert(input: &Self::CreateInput) -> crate::Result<(Self::Id, Vec<SqlValue>)>;

    fn __gom_validate_update_input(input: &Self::UpdateInput) -> crate::Result<()>;

    fn __gom_client_supplied_update_fields(input: &Self::UpdateInput) -> HashSet<&'static str>;

    fn __gom_reset_principal_key_update(input: &mut Self::UpdateInput);

    fn __gom_build_update_assignments(
        input: &Self::UpdateInput,
    ) -> crate::Result<(Vec<String>, Vec<&'static str>, Vec<SqlValue>)>;

    fn __gom_managed_version_guard_sql() -> String;

    fn __gom_require_version_headroom(&self) -> crate::Result<()>;

    fn __gom_validate_scalar_write_filter(filter: &Self::WhereInput) -> crate::Result<()>;

    fn __gom_queue_change<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        entity: &'a Self,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a;
}

/// Fetch a single row by bound primary key inside a mutation transaction.
#[doc(hidden)]
pub async fn __fetch_by_bound_id<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: SqlValue,
    lock_suffix: &str,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let sql = B::DIALECT.normalize_sql(
        &format!(
            "SELECT {} FROM {}{} WHERE {} = ?{}",
            <T as DatabaseEntity>::column_names().join(", "),
            T::__GOM_SQL_TABLE_NAME,
            T::__GOM_UPSERT_READ_LOCK_HINT,
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            lock_suffix,
        ),
        1,
    );
    let values = [key];
    let rows = hook_ctx.fetch_rows(&sql, &values).await?;
    rows.first().map(T::from_row).transpose()
}

/// Insert a single row inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __insert_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    mut input: T::CreateInput,
) -> crate::Result<T>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<T> = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;

        let db = hook_ctx.__policy();
        let mut write_ctx = WriteInputContext::internal(T::__GOM_ENTITY_NAME, hook_ctx);
        db.run_before_create_with_context(
            &mut write_ctx,
            &mut input as &mut (dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;
        __apply_repository_create_fields::<B, T::CreateInput>(
            &db,
            T::__GOM_ENTITY_NAME,
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;

        let (created_pk, bind_values) = T::__gom_prepare_insert(&input)?;
        let sql = B::DIALECT.normalize_sql(T::__GOM_INSERT_SQL, 1);

        hook_ctx
            .run_mutation_hook(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::__GOM_ENTITY_NAME,
                    table_name: T::__GOM_TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(&created_pk),
                    changes: mutation_changes(T::__GOM_CREATE_MUTATION_FIELDS, &bind_values),
                    before_state: None,
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;

        hook_ctx.execute(&sql, &bind_values).await?;
        let entity = __fetch_by_bound_id::<T, B>(hook_ctx, T::__gom_bind_id(&created_pk), "")
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        hook_ctx
            .__ensure_written_row(
                None,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                &entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let after_state = Some(entity.__gom_capture_state()?);

        hook_ctx
            .run_mutation_hook(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Created,
                    entity_name: T::__GOM_ENTITY_NAME,
                    table_name: T::__GOM_TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(entity.__gom_pk_ref()),
                    changes: mutation_changes(T::__GOM_CREATE_MUTATION_FIELDS, &bind_values),
                    before_state: None,
                    after_state,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;

        T::__gom_queue_change(hook_ctx, ChangeAction::Created, &entity).await?;
        Ok(entity)
    }
    .await;
    tracker.finish(&result);
    result
}

/// Insert a single row through any [`PoolProvider`].
#[doc(hidden)]
pub async fn __insert<T, B, P>(provider: &P, input: T::CreateInput) -> crate::Result<T>
where
    B: WriteBackend,
    P: PoolProvider<B> + Any,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let pool_database;
    let db = match (provider as &dyn Any).downcast_ref::<Database<B>>() {
        Some(db) => db,
        None => {
            pool_database = Box::new(Database::<B>::__gom_default_for_pool(
                provider.pool().clone(),
            ));
            &*pool_database
        }
    };
    db.ensure_entity_access(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let entity = __insert_in_context::<T, B>(&mut hook_ctx, input).await?;
    hook_ctx.commit_and_emit().await?;
    Ok(entity)
}

/// Insert multiple rows in one transaction.
#[doc(hidden)]
pub async fn __insert_many<T, B, I>(db: &Database<B>, inputs: I) -> crate::Result<Vec<T>>
where
    B: WriteBackend,
    I: IntoIterator<Item = T::CreateInput>,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;

    let inputs: Vec<T::CreateInput> = inputs.into_iter().collect();
    if inputs.is_empty() {
        return Ok(Vec::new());
    }

    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let mut entities = Vec::with_capacity(inputs.len());
    for input in inputs {
        entities.push(__insert_in_context::<T, B>(&mut hook_ctx, input).await?);
    }
    hook_ctx.commit_and_emit().await?;
    Ok(entities)
}

async fn update_by_id_body<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    mut input: T::UpdateInput,
    in_mutation_context: bool,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let current_entity = if in_mutation_context {
        __fetch_by_bound_id::<T, B>(
            hook_ctx,
            T::__gom_bind_id(id),
            T::__GOM_WRITE_READ_LOCK_SUFFIX,
        )
        .await?
    } else {
        let predicate = format!(
            "{} = {}",
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            B::placeholder(1),
        );
        EntityQuery::<T, B>::new()
            .where_clause(&predicate, T::__gom_bind_id(id))
            .fetch_one_for_write_in_transaction(hook_ctx)
            .await?
    };
    let Some(current_entity) = current_entity else {
        return Ok(None);
    };

    let db = hook_ctx.__policy();
    db.ensure_writable_row(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessSurface::Repository,
        &current_entity as &(dyn Any + Send + Sync),
    )
    .await
    .map_err(sqlx_error_from_graphql)?;

    {
        let mut write_ctx = if in_mutation_context {
            WriteInputContext::internal(T::__GOM_ENTITY_NAME, hook_ctx)
        } else {
            WriteInputContext::repository_in_transaction(T::__GOM_ENTITY_NAME, hook_ctx)
        };
        db.run_before_update_with_context(
            &mut write_ctx,
            Some(&current_entity as &(dyn Any + Send + Sync)),
            &mut input as &mut (dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    }

    let existing = Some(&current_entity as &(dyn Any + Send + Sync));
    T::authorize_repository_update_fields(&db, existing, &input as &(dyn Any + Send + Sync))
        .await?;
    __apply_repository_update_fields::<B, T::UpdateInput>(
        &db,
        T::__GOM_ENTITY_NAME,
        existing,
        &input,
        T::__GOM_UPDATE_FIELDS,
    )
    .await?;

    let (set_clauses, changed_fields, mut values) = T::__gom_build_update_assignments(&input)?;
    if set_clauses.is_empty() {
        return Err(runtime_error("No fields to update"));
    }

    current_entity.__gom_require_version_headroom()?;
    let before_state = current_entity.__gom_capture_state()?;
    let changes = mutation_changes(&changed_fields, &values);
    hook_ctx
        .run_mutation_hook(
            None,
            &MutationEvent {
                phase: MutationPhase::Before,
                action: ChangeAction::Updated,
                entity_name: T::__GOM_ENTITY_NAME,
                table_name: T::__GOM_TABLE_NAME,
                metadata: T::metadata(),
                id: T::__gom_id_string(current_entity.__gom_pk_ref()),
                changes: changes.clone(),
                before_state: Some(before_state.clone()),
                after_state: None,
            },
        )
        .await
        .map_err(sqlx_error_from_graphql)?;

    let sql = B::DIALECT.normalize_sql(
        &format!(
            "UPDATE {} SET {} WHERE {} = ?{}",
            T::__GOM_SQL_TABLE_NAME,
            set_clauses.join(", "),
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            T::__gom_managed_version_guard_sql(),
        ),
        1,
    );
    values.push(T::__gom_bind_id(id));

    let result = hook_ctx.execute(&sql, &values).await?;
    if B::rows_affected(&result) != 1 {
        return Err(runtime_error(
            "authorized update did not affect the exact locked row",
        ));
    }

    let entity = __fetch_by_bound_id::<T, B>(
        hook_ctx,
        T::__gom_bind_id(id),
        T::__GOM_WRITE_READ_LOCK_SUFFIX,
    )
    .await?;
    let Some(entity) = entity else {
        return Ok(None);
    };
    hook_ctx
        .__ensure_written_row(
            None,
            T::__GOM_ENTITY_NAME,
            T::metadata().write_policy,
            EntityAccessSurface::Repository,
            &entity as &(dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    let after_state = Some(entity.__gom_capture_state()?);

    hook_ctx
        .run_mutation_hook(
            None,
            &MutationEvent {
                phase: MutationPhase::After,
                action: ChangeAction::Updated,
                entity_name: T::__GOM_ENTITY_NAME,
                table_name: T::__GOM_TABLE_NAME,
                metadata: T::metadata(),
                id: T::__gom_id_string(entity.__gom_pk_ref()),
                changes,
                before_state: Some(before_state),
                after_state,
            },
        )
        .await
        .map_err(sqlx_error_from_graphql)?;

    T::__gom_queue_change(hook_ctx, ChangeAction::Updated, &entity).await?;
    Ok(Some(entity))
}

/// Update one row by primary key inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __update_by_id_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_update_input(&input)?;
        update_by_id_body::<T, B>(hook_ctx, id, input, true).await
    }
    .await;
    tracker.finish(&result);
    result
}

/// Update one row by primary key in a standalone transaction.
#[doc(hidden)]
pub async fn __update_by_id<T, B>(
    db: &Database<B>,
    id: &T::Id,
    input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;
    T::__gom_validate_update_input(&input)?;

    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let entity = update_by_id_body::<T, B>(&mut hook_ctx, id, input, false).await?;
    let Some(entity) = entity else {
        return Ok(None);
    };
    hook_ctx.commit_and_emit().await?;
    Ok(Some(entity))
}

/// Bulk-update rows matching `where_input` inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __update_where_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<i64> = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        if where_input.is_empty() {
            return Err(runtime_error(
                "Where filter is required for bulk update and must not be empty",
            ));
        }
        T::__gom_validate_update_input(&input)?;

        let matched_entities = EntityQuery::<T, B>::new()
            .filter_with_entity_matching(&where_input)
            .fetch_all_for_write_in_transaction(hook_ctx)
            .await?;
        if matched_entities.is_empty() {
            return Ok(0);
        }

        let db = hook_ctx.__policy();
        for entity in &matched_entities {
            db.ensure_writable_row(
                None,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }

        let original_input = input;
        let mut row_plans = Vec::with_capacity(matched_entities.len());
        for policy_entity in &matched_entities {
            let mut input = original_input.clone();
            {
                let mut write_ctx = WriteInputContext::internal(T::__GOM_ENTITY_NAME, hook_ctx);
                db.run_before_update_with_context(
                    &mut write_ctx,
                    Some(policy_entity as &(dyn Any + Send + Sync)),
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            let existing = Some(policy_entity as &(dyn Any + Send + Sync));
            T::authorize_repository_update_fields(
                &db,
                existing,
                &input as &(dyn Any + Send + Sync),
            )
            .await?;
            __apply_repository_update_fields::<B, T::UpdateInput>(
                &db,
                T::__GOM_ENTITY_NAME,
                existing,
                &input,
                T::__GOM_UPDATE_FIELDS,
            )
            .await?;

            let (set_clauses, changed_fields, values) = T::__gom_build_update_assignments(&input)?;
            if set_clauses.is_empty() {
                return Err(runtime_error("No fields to update"));
            }
            let changes = mutation_changes(&changed_fields, &values);
            let sql = B::DIALECT.normalize_sql(
                &format!(
                    "UPDATE {} SET {} WHERE {} = ?{}",
                    T::__GOM_SQL_TABLE_NAME,
                    set_clauses.join(", "),
                    B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
                    T::__gom_managed_version_guard_sql(),
                ),
                1,
            );
            row_plans.push((sql, values, changes));
        }

        for entity in &matched_entities {
            entity.__gom_require_version_headroom()?;
        }
        for (entity, (_, _, changes)) in matched_entities.iter().zip(&row_plans) {
            hook_ctx
                .run_mutation_hook(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Updated,
                        entity_name: T::__GOM_ENTITY_NAME,
                        table_name: T::__GOM_TABLE_NAME,
                        metadata: T::metadata(),
                        id: T::__gom_id_string(entity.__gom_pk_ref()),
                        changes: changes.clone(),
                        before_state: Some(entity.__gom_capture_state()?),
                        after_state: None,
                    },
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
        }

        let mut affected = 0_i64;
        for (entity, (sql, values, _)) in matched_entities.iter().zip(&row_plans) {
            let mut row_values = values.clone();
            row_values.push(T::__gom_bind_id(entity.__gom_pk_ref()));
            let result = hook_ctx.execute(sql, &row_values).await?;
            if B::rows_affected(&result) != 1 {
                return Err(runtime_error(
                    "authorized bulk update did not affect an exact locked row",
                ));
            }
            affected = affected
                .checked_add(1)
                .ok_or_else(|| runtime_error("bulk update affected-row count overflow"))?;
        }

        for (previous, (_, _, changes)) in matched_entities.into_iter().zip(row_plans) {
            let entity = __fetch_by_bound_id::<T, B>(
                hook_ctx,
                T::__gom_bind_id(previous.__gom_pk_ref()),
                T::__GOM_WRITE_READ_LOCK_SUFFIX,
            )
            .await?
            .ok_or_else(|| {
                runtime_error("authorized bulk update row disappeared before after-hook")
            })?;
            hook_ctx
                .__ensure_written_row(
                    None,
                    T::__GOM_ENTITY_NAME,
                    T::metadata().write_policy,
                    EntityAccessSurface::Repository,
                    &entity as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            hook_ctx
                .run_mutation_hook(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Updated,
                        entity_name: T::__GOM_ENTITY_NAME,
                        table_name: T::__GOM_TABLE_NAME,
                        metadata: T::metadata(),
                        id: T::__gom_id_string(entity.__gom_pk_ref()),
                        changes,
                        before_state: Some(previous.__gom_capture_state()?),
                        after_state: Some(entity.__gom_capture_state()?),
                    },
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            T::__gom_queue_change(hook_ctx, ChangeAction::Updated, &entity).await?;
        }

        Ok(affected)
    }
    .await;
    tracker.finish(&result);
    result
}

/// Bulk-update rows matching `where_input` for both repository and GraphQL callers.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn __update_where_with_auth<T, B>(
    db: &Database<B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
    auth_context: Option<&DbAuthContext>,
    request: Option<__GeneratedWriteRequestAuthority<'_, '_>>,
    notification_rows: Option<&mut Vec<T>>,
    outcome: Option<&MutationOutcomeTracker>,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    T::__gom_validate_scalar_write_filter(&where_input)?;
    if where_input.is_empty() {
        return Err(runtime_error(
            "Where filter is required for bulk update and must not be empty",
        ));
    }

    let write_entity = GeneratedWriteEntity::of::<T>();
    let graphql_ctx = request.map(|(ctx, _)| ctx);
    let access_surface = write_entity.__admit_bulk(db, request).await?;
    T::__gom_validate_update_input(&input)?;

    let mut hook_ctx =
        MutationContext::<B>::begin_with_auth(db, TransactionMode::StateMachine, auth_context)
            .await?;
    let matched_entities = Box::pin(bulk_write_targets::<T, B>(
        db,
        request,
        &mut hook_ctx,
        EntityQuery::<T, B>::new().filter_with_entity_matching(&where_input),
        |entity: &T| T::__gom_bind_id(entity.__gom_pk_ref()),
    ))
    .await?;

    if T::__GOM_HAS_NOTIFY_HANDLER && graphql_ctx.is_some() && matched_entities.len() > 1000 {
        return Err(sqlx_error_from_public(OrmPublicError::with_message(
            OrmErrorCode::InvalidInput,
            "notify_with bulk writes are limited to 1000 rows",
        )));
    }
    if matched_entities.is_empty() {
        return Ok(0);
    }

    let original_input = input;
    let client_supplied = T::__gom_client_supplied_update_fields(&original_input);
    let mut row_inputs = Vec::with_capacity(matched_entities.len());
    let mut omitted_fields: HashSet<&'static str> = HashSet::new();
    for policy_entity in &matched_entities {
        let mut input = original_input.clone();
        if let Some(ctx) = graphql_ctx {
            {
                let mut write_ctx = WriteInputContext::graphql_in_transaction(
                    ctx,
                    T::__GOM_ENTITY_NAME,
                    &mut hook_ctx,
                );
                db.run_before_update_with_context(
                    &mut write_ctx,
                    Some(policy_entity as &(dyn Any + Send + Sync)),
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            T::__gom_reset_principal_key_update(&mut input);
            __apply_bulk_update_fields::<B, T::UpdateInput>(
                db,
                ctx,
                T::__GOM_ENTITY_NAME,
                policy_entity as &(dyn Any + Send + Sync),
                &mut input,
                &client_supplied,
                &mut omitted_fields,
                T::__GOM_UPDATE_FIELDS,
            )
            .await?;
        } else {
            {
                let mut write_ctx = WriteInputContext::repository_in_transaction(
                    T::__GOM_ENTITY_NAME,
                    &mut hook_ctx,
                );
                db.run_before_update_with_context(
                    &mut write_ctx,
                    Some(policy_entity as &(dyn Any + Send + Sync)),
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            let existing = Some(policy_entity as &(dyn Any + Send + Sync));
            T::authorize_repository_update_fields(db, existing, &input as &(dyn Any + Send + Sync))
                .await?;
            __apply_repository_update_fields::<B, T::UpdateInput>(
                db,
                T::__GOM_ENTITY_NAME,
                existing,
                &input,
                T::__GOM_UPDATE_FIELDS,
            )
            .await?;
        }
        row_inputs.push(input);
    }

    let mut row_plans = Vec::with_capacity(matched_entities.len());
    for mut input in row_inputs {
        __apply_bulk_update_omissions(&mut input, &omitted_fields, T::__GOM_UPDATE_FIELDS);
        let (set_clauses, changed_fields, values) = T::__gom_build_update_assignments(&input)?;
        if set_clauses.is_empty() {
            return Err(runtime_error("No fields to update"));
        }
        let changes = mutation_changes(&changed_fields, &values);
        let sql = B::DIALECT.normalize_sql(
            &format!(
                "UPDATE {} SET {} WHERE {} = ?{}",
                T::__GOM_SQL_TABLE_NAME,
                set_clauses.join(", "),
                B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
                T::__gom_managed_version_guard_sql(),
            ),
            1,
        );
        row_plans.push((sql, values, changes));
    }

    for entity in &matched_entities {
        entity.__gom_require_version_headroom()?;
    }
    for (entity, (_, _, changes)) in matched_entities.iter().zip(&row_plans) {
        hook_ctx
            .__run_generated_write_hook(
                &write_entity,
                request,
                MutationPhase::Before,
                ChangeAction::Updated,
                T::__gom_id_string(entity.__gom_pk_ref()),
                changes.clone(),
                Some(entity.__gom_capture_state()?),
                None,
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
    }

    if let Some(outcome) = outcome {
        outcome.write_attempted();
    }
    let mut affected = 0_i64;
    for (entity, (sql, values, _)) in matched_entities.iter().zip(&row_plans) {
        let mut row_values = values.clone();
        row_values.push(T::__gom_bind_id(entity.__gom_pk_ref()));
        let result = hook_ctx.execute(sql, &row_values).await?;
        if B::rows_affected(&result) != 1 {
            return Err(runtime_error(
                "authorized bulk update did not affect an exact locked row",
            ));
        }
        affected = affected
            .checked_add(1)
            .ok_or_else(|| runtime_error("bulk update affected-row count overflow"))?;
    }

    let mut committed_rows = Vec::new();
    for (previous, (_, _, changes)) in matched_entities.into_iter().zip(row_plans) {
        let entity = __fetch_by_bound_id::<T, B>(
            &mut hook_ctx,
            T::__gom_bind_id(previous.__gom_pk_ref()),
            T::__GOM_WRITE_READ_LOCK_SUFFIX,
        )
        .await?
        .ok_or_else(|| runtime_error("authorized bulk update row disappeared before after-hook"))?;
        hook_ctx
            .__ensure_written_row(
                graphql_ctx,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                access_surface,
                &entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        hook_ctx
            .__run_generated_write_hook(
                &write_entity,
                request,
                MutationPhase::After,
                ChangeAction::Updated,
                T::__gom_id_string(entity.__gom_pk_ref()),
                changes,
                Some(previous.__gom_capture_state()?),
                Some(entity.__gom_capture_state()?),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change(&mut hook_ctx, ChangeAction::Updated, &entity).await?;
        if notification_rows.is_some() {
            committed_rows.push(entity);
        }
    }

    hook_ctx.commit_and_emit_tracked(outcome).await?;
    if let Some(rows) = notification_rows {
        rows.extend(committed_rows);
    }
    Ok(affected)
}

async fn delete_by_id_body<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    in_mutation_context: bool,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let entity = if in_mutation_context {
        __fetch_by_bound_id::<T, B>(
            hook_ctx,
            T::__gom_bind_id(id),
            T::__GOM_WRITE_READ_LOCK_SUFFIX,
        )
        .await?
    } else {
        let predicate = format!(
            "{} = {}",
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            B::placeholder(1),
        );
        EntityQuery::<T, B>::new()
            .where_clause(&predicate, T::__gom_bind_id(id))
            .fetch_one_for_write_in_transaction(hook_ctx)
            .await?
    };
    let Some(entity) = entity else {
        return Ok(false);
    };

    let db = hook_ctx.__policy();
    db.ensure_writable_row(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessSurface::Repository,
        &entity as &(dyn Any + Send + Sync),
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    let before_state = entity.__gom_capture_state()?;

    hook_ctx
        .run_mutation_hook(
            None,
            &MutationEvent {
                phase: MutationPhase::Before,
                action: ChangeAction::Deleted,
                entity_name: T::__GOM_ENTITY_NAME,
                table_name: T::__GOM_TABLE_NAME,
                metadata: T::metadata(),
                id: T::__gom_id_string(entity.__gom_pk_ref()),
                changes: Vec::new(),
                before_state: Some(before_state.clone()),
                after_state: None,
            },
        )
        .await
        .map_err(sqlx_error_from_graphql)?;

    let sql = B::DIALECT.normalize_sql(
        &format!(
            "DELETE FROM {} WHERE {} = ?",
            T::__GOM_SQL_TABLE_NAME,
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
        ),
        1,
    );
    let values = [T::__gom_bind_id(id)];
    let result = hook_ctx.execute(&sql, &values).await?;
    if B::rows_affected(&result) != 1 {
        return Err(runtime_error(
            "authorized delete did not affect the exact locked row",
        ));
    }

    hook_ctx
        .run_mutation_hook(
            None,
            &MutationEvent {
                phase: MutationPhase::After,
                action: ChangeAction::Deleted,
                entity_name: T::__GOM_ENTITY_NAME,
                table_name: T::__GOM_TABLE_NAME,
                metadata: T::metadata(),
                id: T::__gom_id_string(entity.__gom_pk_ref()),
                changes: Vec::new(),
                before_state: Some(before_state),
                after_state: None,
            },
        )
        .await
        .map_err(sqlx_error_from_graphql)?;

    T::__gom_queue_change(hook_ctx, ChangeAction::Deleted, &entity).await?;
    Ok(true)
}

/// Delete one row by primary key inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __delete_by_id_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        delete_by_id_body::<T, B>(hook_ctx, id, true).await
    }
    .await;
    tracker.finish(&result);
    result
}

/// Delete one row by primary key in a standalone transaction.
#[doc(hidden)]
pub async fn __delete_by_id<T, B>(db: &Database<B>, id: &T::Id) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let deleted = delete_by_id_body::<T, B>(&mut hook_ctx, id, false).await?;
    if !deleted {
        return Ok(false);
    }
    hook_ctx.commit_and_emit().await?;
    Ok(true)
}

/// Bulk-delete rows matching `where_input` inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __delete_where_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<i64> = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        if where_input.is_empty() {
            return Err(runtime_error(
                "Where filter is required for bulk delete and must not be empty",
            ));
        }

        let matched_entities = EntityQuery::<T, B>::new()
            .filter_with_entity_matching(&where_input)
            .fetch_all_for_write_in_transaction(hook_ctx)
            .await?;
        if matched_entities.is_empty() {
            return Ok(0);
        }

        let db = hook_ctx.__policy();
        for entity in &matched_entities {
            db.ensure_writable_row(
                None,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }

        for entity in &matched_entities {
            hook_ctx
                .run_mutation_hook(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Deleted,
                        entity_name: T::__GOM_ENTITY_NAME,
                        table_name: T::__GOM_TABLE_NAME,
                        metadata: T::metadata(),
                        id: T::__gom_id_string(entity.__gom_pk_ref()),
                        changes: Vec::new(),
                        before_state: Some(entity.__gom_capture_state()?),
                        after_state: None,
                    },
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
        }

        let sql = B::DIALECT.normalize_sql(
            &format!(
                "DELETE FROM {} WHERE {} = ?",
                T::__GOM_SQL_TABLE_NAME,
                B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            ),
            1,
        );
        let mut deleted = 0_i64;
        for entity in &matched_entities {
            let values = [T::__gom_bind_id(entity.__gom_pk_ref())];
            let result = hook_ctx.execute(&sql, &values).await?;
            if B::rows_affected(&result) != 1 {
                return Err(runtime_error(
                    "authorized bulk delete did not affect an exact locked row",
                ));
            }
            deleted = deleted
                .checked_add(1)
                .ok_or_else(|| runtime_error("bulk delete affected-row count overflow"))?;
        }

        for entity in matched_entities {
            hook_ctx
                .run_mutation_hook(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Deleted,
                        entity_name: T::__GOM_ENTITY_NAME,
                        table_name: T::__GOM_TABLE_NAME,
                        metadata: T::metadata(),
                        id: T::__gom_id_string(entity.__gom_pk_ref()),
                        changes: Vec::new(),
                        before_state: Some(entity.__gom_capture_state()?),
                        after_state: None,
                    },
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            T::__gom_queue_change(hook_ctx, ChangeAction::Deleted, &entity).await?;
        }

        Ok(deleted)
    }
    .await;
    tracker.finish(&result);
    result
}

/// Bulk-delete rows matching `where_input` for both repository and GraphQL callers.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn __delete_matching_with_auth<T, B>(
    db: &Database<B>,
    where_input: T::WhereInput,
    auth_context: Option<&DbAuthContext>,
    request: Option<__GeneratedWriteRequestAuthority<'_, '_>>,
    allow_empty_filter: bool,
    notification_rows: Option<&mut Vec<T>>,
    outcome: Option<&MutationOutcomeTracker>,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    T::__gom_validate_scalar_write_filter(&where_input)?;
    if where_input.is_empty() && !allow_empty_filter {
        return Err(runtime_error(
            "Where filter is required for bulk delete and must not be empty",
        ));
    }

    let write_entity = GeneratedWriteEntity::of::<T>();
    let graphql_ctx = request.map(|(ctx, _)| ctx);
    write_entity.__admit_bulk(db, request).await?;
    let mut hook_ctx =
        MutationContext::<B>::begin_with_auth(db, TransactionMode::StateMachine, auth_context)
            .await?;
    let matched_entities = Box::pin(bulk_write_targets::<T, B>(
        db,
        request,
        &mut hook_ctx,
        EntityQuery::<T, B>::new().filter_with_entity_matching(&where_input),
        |entity: &T| T::__gom_bind_id(entity.__gom_pk_ref()),
    ))
    .await?;

    if T::__GOM_HAS_NOTIFY_HANDLER && graphql_ctx.is_some() && matched_entities.len() > 1000 {
        return Err(sqlx_error_from_public(OrmPublicError::with_message(
            OrmErrorCode::InvalidInput,
            "notify_with bulk writes are limited to 1000 rows",
        )));
    }
    if matched_entities.is_empty() {
        return Ok(0);
    }

    for entity in &matched_entities {
        hook_ctx
            .__run_generated_write_hook(
                &write_entity,
                request,
                MutationPhase::Before,
                ChangeAction::Deleted,
                T::__gom_id_string(entity.__gom_pk_ref()),
                Vec::new(),
                Some(entity.__gom_capture_state()?),
                None,
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
    }

    let sql = B::DIALECT.normalize_sql(
        &format!(
            "DELETE FROM {} WHERE {} = ?",
            T::__GOM_SQL_TABLE_NAME,
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
        ),
        1,
    );
    if let Some(outcome) = outcome {
        outcome.write_attempted();
    }
    let mut deleted = 0_i64;
    for entity in &matched_entities {
        let values = [T::__gom_bind_id(entity.__gom_pk_ref())];
        let result = hook_ctx.execute(&sql, &values).await?;
        if B::rows_affected(&result) != 1 {
            return Err(runtime_error(
                "authorized bulk delete did not affect an exact locked row",
            ));
        }
        deleted = deleted
            .checked_add(1)
            .ok_or_else(|| runtime_error("bulk delete affected-row count overflow"))?;
    }

    for entity in &matched_entities {
        hook_ctx
            .__run_generated_write_hook(
                &write_entity,
                request,
                MutationPhase::After,
                ChangeAction::Deleted,
                T::__gom_id_string(entity.__gom_pk_ref()),
                Vec::new(),
                Some(entity.__gom_capture_state()?),
                None,
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change(&mut hook_ctx, ChangeAction::Deleted, entity).await?;
    }

    hook_ctx.commit_and_emit_tracked(outcome).await?;
    if let Some(rows) = notification_rows {
        rows.extend(matched_entities);
    }
    Ok(deleted)
}

/// Replace all rows for an entity in one transaction.
#[doc(hidden)]
pub async fn __replace_all<T, B, I>(db: &Database<B>, inputs: I) -> crate::Result<Vec<T>>
where
    B: WriteBackend,
    I: IntoIterator<Item = T::CreateInput>,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::__GOM_ENTITY_NAME,
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;

    let inputs: Vec<T::CreateInput> = inputs.into_iter().collect();
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let existing_entities = EntityQuery::<T, B>::new()
        .fetch_all_for_write_in_transaction(&mut hook_ctx)
        .await?;

    for entity in &existing_entities {
        db.ensure_writable_row(
            None,
            T::__GOM_ENTITY_NAME,
            T::metadata().write_policy,
            EntityAccessSurface::Repository,
            entity as &(dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    }

    for entity in &existing_entities {
        hook_ctx
            .run_mutation_hook(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Deleted,
                    entity_name: T::__GOM_ENTITY_NAME,
                    table_name: T::__GOM_TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(entity.__gom_pk_ref()),
                    changes: Vec::new(),
                    before_state: Some(entity.__gom_capture_state()?),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
    }

    if !existing_entities.is_empty() {
        let sql = B::DIALECT.normalize_sql(
            &format!(
                "DELETE FROM {} WHERE {} = ?",
                T::__GOM_SQL_TABLE_NAME,
                B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            ),
            1,
        );
        for entity in &existing_entities {
            let values = [T::__gom_bind_id(entity.__gom_pk_ref())];
            let result = hook_ctx.execute(&sql, &values).await?;
            if B::rows_affected(&result) != 1 {
                return Err(runtime_error(
                    "replace_all did not delete an exact locked row",
                ));
            }
        }
    }

    for entity in &existing_entities {
        hook_ctx
            .run_mutation_hook(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Deleted,
                    entity_name: T::__GOM_ENTITY_NAME,
                    table_name: T::__GOM_TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(entity.__gom_pk_ref()),
                    changes: Vec::new(),
                    before_state: Some(entity.__gom_capture_state()?),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change(&mut hook_ctx, ChangeAction::Deleted, entity).await?;
    }

    let mut inserted = Vec::with_capacity(inputs.len());
    for input in inputs {
        inserted.push(__insert_in_context::<T, B>(&mut hook_ctx, input).await?);
    }

    hook_ctx.commit_and_emit().await?;
    Ok(inserted)
}

/// Bounded bulk update inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __update_where_bounded_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<BoundedMutationOutcome> = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        if where_input.is_empty() {
            return Err(runtime_error(
                "bounded update requires a non-empty typed filter",
            ));
        }
        T::__gom_validate_update_input(&input)?;
        let query = EntityQuery::<T, B>::new().filter_with_entity_matching(&where_input);
        let rows = hook_ctx
            .__fetch_bounded_mutation_sentinel(query, limit)
            .await?;
        let maximum = usize::try_from(limit.get())
            .map_err(|_| runtime_error("bounded update limit conversion overflow"))?;
        if rows.len() > maximum {
            return Ok(BoundedMutationOutcome::LimitExceeded {
                maximum: limit.get(),
            });
        }
        let db = hook_ctx.__policy();
        for row in &rows {
            db.ensure_writable_row(
                None,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                row as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }
        let selected = u32::try_from(rows.len())
            .map_err(|_| runtime_error("bounded update selected-row count overflow"))?;
        let ids: Vec<T::Id> = rows.iter().map(|row| row.__gom_pk_ref().clone()).collect();
        let mut affected = 0_u32;
        for id in ids {
            if __update_by_id_in_context::<T, B>(hook_ctx, &id, input.clone())
                .await?
                .is_some()
            {
                affected = affected
                    .checked_add(1)
                    .ok_or_else(|| runtime_error("bounded update affected-row count overflow"))?;
            }
        }
        if affected != selected {
            return Err(runtime_error("bounded update cardinality changed"));
        }
        Ok(BoundedMutationOutcome::Applied { affected })
    }
    .await;
    tracker.finish(&result);
    result
}

/// Bounded bulk delete inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __delete_where_bounded_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<BoundedMutationOutcome> = async {
        hook_ctx
            .database()
            .ensure_row_write_provider(T::__GOM_ENTITY_NAME, T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        if where_input.is_empty() {
            return Err(runtime_error(
                "bounded delete requires a non-empty typed filter",
            ));
        }
        let query = EntityQuery::<T, B>::new().filter_with_entity_matching(&where_input);
        let rows = hook_ctx
            .__fetch_bounded_mutation_sentinel(query, limit)
            .await?;
        let maximum = usize::try_from(limit.get())
            .map_err(|_| runtime_error("bounded delete limit conversion overflow"))?;
        if rows.len() > maximum {
            return Ok(BoundedMutationOutcome::LimitExceeded {
                maximum: limit.get(),
            });
        }
        let db = hook_ctx.__policy();
        for row in &rows {
            db.ensure_writable_row(
                None,
                T::__GOM_ENTITY_NAME,
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                row as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }
        let selected = u32::try_from(rows.len())
            .map_err(|_| runtime_error("bounded delete selected-row count overflow"))?;
        let ids: Vec<T::Id> = rows.iter().map(|row| row.__gom_pk_ref().clone()).collect();
        let mut affected = 0_u32;
        for id in ids {
            if __delete_by_id_in_context::<T, B>(hook_ctx, &id).await? {
                affected = affected
                    .checked_add(1)
                    .ok_or_else(|| runtime_error("bounded delete affected-row count overflow"))?;
            }
        }
        if affected != selected {
            return Err(runtime_error("bounded delete cardinality changed"));
        }
        Ok(BoundedMutationOutcome::Applied { affected })
    }
    .await;
    tracker.finish(&result);
    result
}

/// Authorized single-key repository lookup shared by every entity.
#[doc(hidden)]
pub async fn __find_by_key<T, B>(
    db: &Database<B>,
    entity_name: &'static str,
    where_clause: &str,
    key_values: Vec<SqlValue>,
) -> crate::Result<Option<T>>
where
    B: OrmBackend,
    T: Entity + DatabaseEntity + DatabaseRls + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    db.ensure_entity_access(
        None,
        entity_name,
        T::metadata().read_policy,
        EntityAccessKind::Read,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;

    let entity = with_repository_read_visibility(
        db,
        EntityQuery::<T, B>::new().where_values(where_clause, key_values),
    )
    .await?
    .fetch_one(db)
    .await?;

    if let Some(ref loaded) = entity {
        if !db
            .can_read_row(
                None,
                entity_name,
                T::metadata().read_policy,
                EntityAccessSurface::Repository,
                loaded as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?
        {
            return Ok(None);
        }
        for field in T::repository_field_policies() {
            db.ensure_repository_readable_field(
                None,
                entity_name,
                field.api_name,
                field.read_policy,
                Some(loaded as &(dyn Any + Send + Sync)),
            )
            .await
            .map_err(sqlx_error_from_public)?;
        }
    }

    Ok(entity)
}

/// Fuzzy repository search shared by every entity.
#[doc(hidden)]
pub async fn __search_similar<T, W, O, B>(
    pool: &B::Pool,
    field: &str,
    query: &str,
    threshold: f64,
    filter: Option<W>,
    limit: Option<i64>,
    get_field: for<'a, 'b> fn(&'a T, &'b str) -> Option<&'a str>,
) -> crate::Result<Vec<(T, f64)>>
where
    B: OrmBackend,
    T: Entity + DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    W: DatabaseFilter + Clone + Send + Sync + 'static,
    O: DatabaseOrderBy + Clone + Send + Sync + 'static,
{
    let mut q = FindQuery::<T, W, O, B>::new(pool);
    if let Some(f) = filter {
        q = q.filter(f);
    }
    if let Some(l) = limit {
        let candidates = similar_search_candidate_limit(l)?;
        q = q.with_max_limit(candidates).limit(candidates);
    }
    let candidates = q.fetch_all().await?;

    let matcher = FuzzyMatcher::new(query).with_threshold(threshold);
    let mut results = matcher.filter_and_score(candidates, |entity| get_field(entity, field));

    if let Some(l) = limit {
        results.truncate(l as usize);
    }

    Ok(results.into_iter().map(|m| (m.entity, m.score)).collect())
}
