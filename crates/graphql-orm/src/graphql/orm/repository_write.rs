//! Hoisted repository write and key-read state machines (#677).
//!
//! Generated entities implement [`GeneratedSingleKeyRepository`] with thin,
//! synchronous per-entity accessors and delegate their repository write methods
//! to the generic functions here instead of expanding a fresh copy of each
//! multi-step async state machine per entity.

use super::{
    __GeneratedWriteRequestAuthority, __apply_bulk_update_fields, __apply_bulk_update_omissions,
    __apply_repository_create_fields, __apply_repository_update_fields, BoundedMutationOutcome,
    ChangeAction, DatabaseBackend, DatabaseEntity, DatabaseFilter, DatabaseOrderBy, DatabaseRls,
    DbAuthContext, Entity, EntityAccessKind, EntityAccessSurface, EntityQuery, EntityState,
    FindQuery, FromSqlRow, FuzzyMatcher, GeneratedCreateField, GeneratedUpdateField,
    GeneratedWriteConfig, GeneratedWriteEntity, MutationContext, MutationEvent, MutationLimit,
    MutationPhase, OrmBackend, PoolProvider, SqlDialect, SqlValue, TransactionMode, WriteBackend,
    WriteInputContext, bulk_write_targets, mutation_changes_for_entity,
    similar_search_candidate_limit, with_repository_read_visibility,
};
use crate::db::Database;
use crate::graphql::errors::{
    MutationOutcomeTracker, OrmErrorCode, OrmPublicError, sqlx_error_from_graphql,
    sqlx_error_from_public,
};
use std::any::Any;
use std::borrow::Cow;
use std::collections::HashSet;
use std::future::Future;

fn runtime_error(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

/// Explicit generated-code call marker required by
/// `graphql_orm::__private::repository_write` helpers to distinguish macro
/// expansions from handwritten application calls.
///
/// Generated code obtains this marker via [`Self::__generated_code_only`]. Because
/// proc-macro expansions live in downstream crates, this type is not a
/// crate-sealed capability; direct construction outside macro expansions is
/// unsupported and carries no stability or policy guarantees.
#[doc(hidden)]
pub struct GeneratedCallToken {
    _marker: (),
}

impl GeneratedCallToken {
    /// Construct a generated-code call marker from macro output.
    #[doc(hidden)]
    pub const fn __generated_code_only() -> Self {
        Self { _marker: () }
    }
}

/// Closed row-locking mode for single-row lookups inside a mutation transaction.
///
/// Rendered strictly per backend dialect so callers cannot supply free-form SQL
/// lock clauses.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowLockMode {
    /// Read without acquiring any row-level lock clause or table hint.
    None,
    /// Post-insert readback of a just-created row: omits PostgreSQL `FOR UPDATE`
    /// (which requires `UPDATE` RLS visibility on newly inserted rows) while
    /// preserving SQL Server's `WITH (UPDLOCK, HOLDLOCK)` table hint.
    CreatedRowReadback,
    /// Acquire the backend's write-decision row lock (`FOR UPDATE` on
    /// PostgreSQL, `WITH (UPDLOCK, HOLDLOCK)` on SQL Server, no clause on
    /// SQLite).
    ForUpdate,
}

impl RowLockMode {
    /// Table-level lock hint rendered immediately after the table name.
    #[doc(hidden)]
    pub const fn __gom_table_hint(self, dialect: DatabaseBackend) -> &'static str {
        match (self, dialect) {
            (Self::CreatedRowReadback | Self::ForUpdate, DatabaseBackend::Mssql) => {
                " WITH (UPDLOCK, HOLDLOCK)"
            }
            (Self::None, _)
            | (
                Self::CreatedRowReadback | Self::ForUpdate,
                DatabaseBackend::Sqlite | DatabaseBackend::Postgres | DatabaseBackend::Mysql,
            ) => "",
        }
    }

    /// Trailing row-lock clause rendered at the end of the `SELECT` statement.
    #[doc(hidden)]
    pub const fn __gom_suffix(self, dialect: DatabaseBackend) -> &'static str {
        match (self, dialect) {
            (Self::ForUpdate, DatabaseBackend::Postgres) => " FOR UPDATE",
            (Self::None | Self::CreatedRowReadback, _)
            | (
                Self::ForUpdate,
                DatabaseBackend::Sqlite | DatabaseBackend::Mssql | DatabaseBackend::Mysql,
            ) => "",
        }
    }
}

fn render_repository_table_name(
    dialect: DatabaseBackend,
    table_name: &'static str,
) -> Cow<'static, str> {
    if dialect == DatabaseBackend::Mssql {
        Cow::Owned(dialect.render_table_identifier_path(table_name))
    } else {
        dialect.render_identifier_path(table_name)
    }
}

fn sql_table_name<T: DatabaseEntity, B: OrmBackend>() -> Cow<'static, str> {
    render_repository_table_name(B::DIALECT, T::TABLE_NAME)
}

fn managed_version_guard_sql<T, B>() -> String
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B>,
{
    match T::__GOM_MANAGED_VERSION_COLUMN {
        Some(column) => format!(
            " AND {} < {}",
            B::DIALECT.quote_identifier_path(column),
            i64::MAX
        ),
        None => String::new(),
    }
}

fn build_primary_key_where_clause(
    dialect: DatabaseBackend,
    primary_keys: &[&str],
) -> crate::Result<String> {
    if primary_keys.is_empty() {
        return Err(runtime_error("entity declares no primary-key columns"));
    }
    Ok(primary_keys
        .iter()
        .enumerate()
        .map(|(index, column)| {
            format!(
                "{} = {}",
                dialect.quote_identifier_path(column),
                dialect.placeholder(index + 1),
            )
        })
        .collect::<Vec<_>>()
        .join(" AND "))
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
    type WhereInput: DatabaseFilter + Default + Clone + Send + Sync + 'static;

    /// Compile-time `INSERT` template emitted by `graphql-orm-macros`.
    ///
    /// Remains an associated `&'static str` constant rather than a runtime
    /// parameter because `INSERT` value lists include backend-specific
    /// macro-synthesized column expressions (spatial constructors, temporal
    /// casts, and default expressions); it is never caller-supplied at runtime.
    const __GOM_INSERT_SQL: &'static str;
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
    const __GOM_MANAGED_VERSION_COLUMN: Option<&'static str>;
    const __GOM_HAS_NOTIFY_HANDLER: bool;
    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_UPDATE_FIELDS: &'static [GeneratedUpdateField<Self::UpdateInput>];

    fn __gom_pk_ref(&self) -> &Self::Id;

    fn __gom_bind_id(id: &Self::Id) -> SqlValue;

    fn __gom_id_string(id: &Self::Id) -> String;

    fn __gom_capture_state(&self) -> crate::Result<EntityState>;

    fn __gom_prepare_insert(input: &Self::CreateInput) -> crate::Result<(Self::Id, Vec<SqlValue>)>;

    /// Refuse create values the declared column types cannot hold. Runs before
    /// and after the create input transform.
    fn __gom_validate_create_input(input: &Self::CreateInput) -> crate::Result<()>;

    fn __gom_validate_update_input(input: &Self::UpdateInput) -> crate::Result<()>;

    fn __gom_client_supplied_update_fields(input: &Self::UpdateInput) -> HashSet<&'static str>;

    fn __gom_reset_principal_key_update(input: &mut Self::UpdateInput);

    fn __gom_build_update_assignments(
        input: &Self::UpdateInput,
    ) -> crate::Result<(Vec<String>, Vec<&'static str>, Vec<SqlValue>)>;

    fn __gom_require_version_headroom(&self) -> crate::Result<()>;

    fn __gom_validate_scalar_write_filter(filter: &Self::WhereInput) -> crate::Result<()>;

    fn __gom_queue_change<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        entity: &'a Self,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a;
}

/// Fetch a single row by bound primary key inside a mutation transaction.
///
/// Generated code only: does not enforce entity or row read policies on its own.
#[doc(hidden)]
pub async fn __fetch_by_bound_id<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: SqlValue,
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    fetch_by_bound_id::<T, B>(hook_ctx, key, lock_mode).await
}

async fn fetch_by_bound_id<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: SqlValue,
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let sql = B::DIALECT.normalize_sql(
        &format!(
            "SELECT {} FROM {}{} WHERE {} = ?{}",
            <T as DatabaseEntity>::column_names().join(", "),
            sql_table_name::<T, B>(),
            lock_mode.__gom_table_hint(B::DIALECT),
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            lock_mode.__gom_suffix(B::DIALECT),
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
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    input: T::CreateInput,
) -> crate::Result<T>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    insert_in_context::<T, B>(hook_ctx, input).await
}

async fn insert_in_context<T, B>(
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;

        let db = hook_ctx.__policy();
        let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
        T::__gom_validate_create_input(&input)?;
        db.run_before_create_with_context(
            &mut write_ctx,
            &mut input as &mut (dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_create_input(&input)?;
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;
        __apply_repository_create_fields::<B, T::CreateInput>(
            &db,
            T::entity_name(),
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;

        let (created_pk, bind_values) = T::__gom_prepare_insert(&input)?;
        let sql = B::DIALECT.normalize_sql(T::__GOM_INSERT_SQL, 1);

        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(&created_pk),
                    changes: mutation_changes_for_entity::<T>(
                        T::__GOM_CREATE_MUTATION_FIELDS,
                        &bind_values,
                    ),
                    before_state: None,
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;

        hook_ctx.execute(&sql, &bind_values).await?;
        let entity = fetch_by_bound_id::<T, B>(
            hook_ctx,
            T::__gom_bind_id(&created_pk),
            RowLockMode::CreatedRowReadback,
        )
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
        hook_ctx
            .__ensure_written_row(
                None,
                T::entity_name(),
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                &entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let after_state = Some(entity.__gom_capture_state()?);

        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: T::__gom_id_string(entity.__gom_pk_ref()),
                    changes: mutation_changes_for_entity::<T>(
                        T::__GOM_CREATE_MUTATION_FIELDS,
                        &bind_values,
                    ),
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
pub async fn __insert<T, B, P>(
    _token: GeneratedCallToken,
    provider: &P,
    input: T::CreateInput,
) -> crate::Result<T>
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
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let entity = insert_in_context::<T, B>(&mut hook_ctx, input).await?;
    hook_ctx.commit_and_emit().await?;
    Ok(entity)
}

/// Insert multiple rows in one transaction.
#[doc(hidden)]
pub async fn __insert_many<T, B, I>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    inputs: I,
) -> crate::Result<Vec<T>>
where
    B: WriteBackend,
    I: IntoIterator<Item = T::CreateInput>,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;

    let inputs: Vec<T::CreateInput> = inputs.into_iter().collect();
    if inputs.is_empty() {
        return Ok(Vec::new());
    }

    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let mut entities = Vec::with_capacity(inputs.len());
    for input in inputs {
        entities.push(insert_in_context::<T, B>(&mut hook_ctx, input).await?);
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
        fetch_by_bound_id::<T, B>(hook_ctx, T::__gom_bind_id(id), RowLockMode::ForUpdate).await?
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
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessSurface::Repository,
        &current_entity as &(dyn Any + Send + Sync),
    )
    .await
    .map_err(sqlx_error_from_graphql)?;

    {
        let mut write_ctx = if in_mutation_context {
            WriteInputContext::internal(T::entity_name(), hook_ctx)
        } else {
            WriteInputContext::repository_in_transaction(T::entity_name(), hook_ctx)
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
        T::entity_name(),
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
    let changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
    hook_ctx
        .__run_entity_mutation_hook::<T>(
            None,
            &MutationEvent {
                phase: MutationPhase::Before,
                action: ChangeAction::Updated,
                entity_name: T::entity_name(),
                table_name: T::TABLE_NAME,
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
            sql_table_name::<T, B>(),
            set_clauses.join(", "),
            B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
            managed_version_guard_sql::<T, B>(),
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

    let entity =
        fetch_by_bound_id::<T, B>(hook_ctx, T::__gom_bind_id(id), RowLockMode::ForUpdate).await?;
    let Some(entity) = entity else {
        return Ok(None);
    };
    hook_ctx
        .__ensure_written_row(
            None,
            T::entity_name(),
            T::metadata().write_policy,
            EntityAccessSurface::Repository,
            &entity as &(dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    let after_state = Some(entity.__gom_capture_state()?);

    hook_ctx
        .__run_entity_mutation_hook::<T>(
            None,
            &MutationEvent {
                phase: MutationPhase::After,
                action: ChangeAction::Updated,
                entity_name: T::entity_name(),
                table_name: T::TABLE_NAME,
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
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    update_by_id_in_context::<T, B>(hook_ctx, id, input).await
}

async fn update_by_id_in_context<T, B>(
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
    _token: GeneratedCallToken,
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
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
    _token: GeneratedCallToken,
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
                T::entity_name(),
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
                let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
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
                T::entity_name(),
                existing,
                &input,
                T::__GOM_UPDATE_FIELDS,
            )
            .await?;

            let (set_clauses, changed_fields, values) = T::__gom_build_update_assignments(&input)?;
            if set_clauses.is_empty() {
                return Err(runtime_error("No fields to update"));
            }
            let changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
            let sql = B::DIALECT.normalize_sql(
                &format!(
                    "UPDATE {} SET {} WHERE {} = ?{}",
                    sql_table_name::<T, B>(),
                    set_clauses.join(", "),
                    B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
                    managed_version_guard_sql::<T, B>(),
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
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Updated,
                        entity_name: T::entity_name(),
                        table_name: T::TABLE_NAME,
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
            let entity = fetch_by_bound_id::<T, B>(
                hook_ctx,
                T::__gom_bind_id(previous.__gom_pk_ref()),
                RowLockMode::ForUpdate,
            )
            .await?
            .ok_or_else(|| {
                runtime_error("authorized bulk update row disappeared before after-hook")
            })?;
            hook_ctx
                .__ensure_written_row(
                    None,
                    T::entity_name(),
                    T::metadata().write_policy,
                    EntityAccessSurface::Repository,
                    &entity as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            hook_ctx
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Updated,
                        entity_name: T::entity_name(),
                        table_name: T::TABLE_NAME,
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

/// Bulk-update rows matching `where_input` on the repository surface.
#[doc(hidden)]
pub async fn __update_where<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    update_where_with_auth::<T, B>(db, where_input, input, None, None, None, None).await
}

/// Bulk-update rows matching `where_input` for both repository and GraphQL callers.
///
/// Crate-private: external callers reach repository bulk updates via [`__update_where`]
/// and GraphQL bulk updates via [`super::write_pipeline::__run_generated_bulk_update`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_where_with_auth<T, B>(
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
                let mut write_ctx =
                    WriteInputContext::graphql_in_transaction(ctx, T::entity_name(), &mut hook_ctx);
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
                T::entity_name(),
                policy_entity as &(dyn Any + Send + Sync),
                &mut input,
                &client_supplied,
                &mut omitted_fields,
                T::__GOM_UPDATE_FIELDS,
            )
            .await?;
        } else {
            {
                let mut write_ctx =
                    WriteInputContext::repository_in_transaction(T::entity_name(), &mut hook_ctx);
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
                T::entity_name(),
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
        let changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
        let sql = B::DIALECT.normalize_sql(
            &format!(
                "UPDATE {} SET {} WHERE {} = ?{}",
                sql_table_name::<T, B>(),
                set_clauses.join(", "),
                B::DIALECT.render_identifier_path(T::PRIMARY_KEY),
                managed_version_guard_sql::<T, B>(),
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
        let entity = fetch_by_bound_id::<T, B>(
            &mut hook_ctx,
            T::__gom_bind_id(previous.__gom_pk_ref()),
            RowLockMode::ForUpdate,
        )
        .await?
        .ok_or_else(|| runtime_error("authorized bulk update row disappeared before after-hook"))?;
        hook_ctx
            .__ensure_written_row(
                graphql_ctx,
                T::entity_name(),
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
        fetch_by_bound_id::<T, B>(hook_ctx, T::__gom_bind_id(id), RowLockMode::ForUpdate).await?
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
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessSurface::Repository,
        &entity as &(dyn Any + Send + Sync),
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    let before_state = entity.__gom_capture_state()?;

    hook_ctx
        .__run_entity_mutation_hook::<T>(
            None,
            &MutationEvent {
                phase: MutationPhase::Before,
                action: ChangeAction::Deleted,
                entity_name: T::entity_name(),
                table_name: T::TABLE_NAME,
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
            sql_table_name::<T, B>(),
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
        .__run_entity_mutation_hook::<T>(
            None,
            &MutationEvent {
                phase: MutationPhase::After,
                action: ChangeAction::Deleted,
                entity_name: T::entity_name(),
                table_name: T::TABLE_NAME,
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
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    delete_by_id_in_context::<T, B>(hook_ctx, id).await
}

async fn delete_by_id_in_context<T, B>(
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        delete_by_id_body::<T, B>(hook_ctx, id, true).await
    }
    .await;
    tracker.finish(&result);
    result
}

/// Delete one row by primary key in a standalone transaction.
#[doc(hidden)]
pub async fn __delete_by_id<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    id: &T::Id,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
    _token: GeneratedCallToken,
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
                T::entity_name(),
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }

        for entity in &matched_entities {
            hook_ctx
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Deleted,
                        entity_name: T::entity_name(),
                        table_name: T::TABLE_NAME,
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
                sql_table_name::<T, B>(),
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
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Deleted,
                        entity_name: T::entity_name(),
                        table_name: T::TABLE_NAME,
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

/// Bulk-delete rows matching `where_input` on the repository surface.
#[doc(hidden)]
pub async fn __delete_where<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    where_input: T::WhereInput,
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    delete_matching_with_auth::<T, B>(db, where_input, None, None, false, None, None).await
}

/// Delete every row for `T` on the repository surface.
#[doc(hidden)]
pub async fn __delete_all<T, B>(_token: GeneratedCallToken, db: &Database<B>) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    delete_matching_with_auth::<T, B>(db, T::WhereInput::default(), None, None, true, None, None)
        .await
}

/// Bulk-delete rows matching `where_input` for both repository and GraphQL callers.
///
/// Crate-private: external callers reach repository bulk deletes via [`__delete_where`]
/// / [`__delete_all`] and GraphQL bulk deletes via
/// [`super::write_pipeline::__run_generated_bulk_delete`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn delete_matching_with_auth<T, B>(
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
            sql_table_name::<T, B>(),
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
pub async fn __replace_all<T, B, I>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    inputs: I,
) -> crate::Result<Vec<T>>
where
    B: WriteBackend,
    I: IntoIterator<Item = T::CreateInput>,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    db.ensure_entity_access(
        None,
        T::entity_name(),
        T::metadata().write_policy,
        EntityAccessKind::Write,
        EntityAccessSurface::Repository,
    )
    .await
    .map_err(sqlx_error_from_graphql)?;
    db.ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
        .map_err(sqlx_error_from_graphql)?;

    let inputs: Vec<T::CreateInput> = inputs.into_iter().collect();
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let existing_entities = EntityQuery::<T, B>::new()
        .fetch_all_for_write_in_transaction(&mut hook_ctx)
        .await?;

    for entity in &existing_entities {
        db.ensure_writable_row(
            None,
            T::entity_name(),
            T::metadata().write_policy,
            EntityAccessSurface::Repository,
            entity as &(dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    }

    for entity in &existing_entities {
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Deleted,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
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
                sql_table_name::<T, B>(),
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
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Deleted,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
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
        inserted.push(insert_in_context::<T, B>(&mut hook_ctx, input).await?);
    }

    hook_ctx.commit_and_emit().await?;
    Ok(inserted)
}

/// Bounded bulk update inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __update_where_bounded_in_context<T, B>(
    _token: GeneratedCallToken,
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
                T::entity_name(),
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
            if update_by_id_in_context::<T, B>(hook_ctx, &id, input.clone())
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
    _token: GeneratedCallToken,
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
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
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
                T::entity_name(),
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
            if delete_by_id_in_context::<T, B>(hook_ctx, &id).await? {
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

/// Authorized primary-key repository lookup shared by every entity.
///
/// The `WHERE` clause is built internally from `<T as DatabaseEntity>::PRIMARY_KEYS`;
/// callers cannot pass free-form SQL predicates.
#[doc(hidden)]
pub async fn __find_by_key<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    key_values: Vec<SqlValue>,
) -> crate::Result<Option<T>>
where
    B: OrmBackend,
    T: Entity + DatabaseEntity + DatabaseRls + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    let primary_keys = <T as DatabaseEntity>::PRIMARY_KEYS;
    if key_values.len() != primary_keys.len() {
        return Err(runtime_error(format!(
            "primary-key bind count mismatch for {}: expected {}, got {}",
            T::entity_name(),
            primary_keys.len(),
            key_values.len(),
        )));
    }
    let where_clause = build_primary_key_where_clause(B::DIALECT, primary_keys)?;
    let entity_name = T::entity_name();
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
        EntityQuery::<T, B>::new().where_values(&where_clause, key_values),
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
#[allow(clippy::too_many_arguments)]
pub async fn __search_similar<T, W, O, B>(
    _token: GeneratedCallToken,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_lock_mode_renders_closed_clauses_per_backend() {
        for dialect in [
            DatabaseBackend::Sqlite,
            DatabaseBackend::Postgres,
            DatabaseBackend::Mssql,
        ] {
            assert_eq!(RowLockMode::None.__gom_table_hint(dialect), "");
            assert_eq!(RowLockMode::None.__gom_suffix(dialect), "");
        }

        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_table_hint(DatabaseBackend::Sqlite),
            ""
        );
        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_suffix(DatabaseBackend::Sqlite),
            ""
        );
        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_table_hint(DatabaseBackend::Postgres),
            ""
        );
        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_suffix(DatabaseBackend::Postgres),
            ""
        );
        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_table_hint(DatabaseBackend::Mssql),
            " WITH (UPDLOCK, HOLDLOCK)"
        );
        assert_eq!(
            RowLockMode::CreatedRowReadback.__gom_suffix(DatabaseBackend::Mssql),
            ""
        );

        assert_eq!(
            RowLockMode::ForUpdate.__gom_table_hint(DatabaseBackend::Sqlite),
            ""
        );
        assert_eq!(
            RowLockMode::ForUpdate.__gom_suffix(DatabaseBackend::Sqlite),
            ""
        );

        assert_eq!(
            RowLockMode::ForUpdate.__gom_table_hint(DatabaseBackend::Postgres),
            ""
        );
        assert_eq!(
            RowLockMode::ForUpdate.__gom_suffix(DatabaseBackend::Postgres),
            " FOR UPDATE"
        );

        assert_eq!(
            RowLockMode::ForUpdate.__gom_table_hint(DatabaseBackend::Mssql),
            " WITH (UPDLOCK, HOLDLOCK)"
        );
        assert_eq!(
            RowLockMode::ForUpdate.__gom_suffix(DatabaseBackend::Mssql),
            ""
        );
    }

    #[test]
    fn primary_key_where_clause_is_built_from_declared_columns_only() {
        assert_eq!(
            build_primary_key_where_clause(DatabaseBackend::Sqlite, &["id"]).unwrap(),
            "\"id\" = ?"
        );
        assert_eq!(
            build_primary_key_where_clause(DatabaseBackend::Postgres, &["tenant_id", "code"])
                .unwrap(),
            "\"tenant_id\" = $1 AND \"code\" = $2"
        );
        assert_eq!(
            build_primary_key_where_clause(DatabaseBackend::Mssql, &["tenant_id", "code"]).unwrap(),
            "[tenant_id] = @P1 AND [code] = @P2"
        );
        assert!(build_primary_key_where_clause(DatabaseBackend::Sqlite, &[]).is_err());
    }

    #[test]
    fn repository_table_names_bracket_mssql_and_preserve_sqlite_postgres() {
        assert_eq!(
            render_repository_table_name(DatabaseBackend::Sqlite, "users"),
            "users"
        );
        assert_eq!(
            render_repository_table_name(DatabaseBackend::Postgres, "users"),
            "users"
        );
        assert_eq!(
            render_repository_table_name(DatabaseBackend::Mssql, "users"),
            "[users]"
        );
        assert_eq!(
            render_repository_table_name(DatabaseBackend::Mssql, "dbo.users"),
            "[dbo].[users]"
        );
    }
}
