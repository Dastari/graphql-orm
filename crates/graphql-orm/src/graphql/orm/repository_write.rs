//! Hoisted repository write and key-read state machines (#677).
//!
//! Generated entities implement [`GeneratedSingleKeyRepository`] with thin,
//! synchronous per-entity accessors and delegate their repository write methods
//! to the generic functions here instead of expanding a fresh copy of each
//! multi-step async state machine per entity.

use super::{
    __GeneratedWriteRequestAuthority, __apply_bulk_update_fields, __apply_bulk_update_omissions,
    __apply_repository_create_fields, __apply_repository_update_fields,
    __apply_repository_upsert_fields, BoundedMutationOutcome, ChangeAction,
    ConditionalUpdateOutcome, DatabaseBackend, DatabaseEntity, DatabaseFilter, DatabaseOrderBy,
    DatabaseRls, DatabaseSchema, DatabaseSearchSchema, DbAuthContext, Entity, EntityAccessKind,
    EntityAccessSurface, EntityQuery, EntityState, FindQuery, FromSqlRow, FuzzyMatcher,
    GeneratedCreateField, GeneratedUpdateField, GeneratedWriteConfig, GeneratedWriteEntity,
    InsertIfAbsentOutcome, MutationContext, MutationContextBoundedDeleteWhere,
    MutationContextBoundedUpdateWhere, MutationContextDeleteByKey, MutationContextInsert,
    MutationContextInsertIfAbsent, MutationContextPredicateUpdate, MutationContextUpdateByKey,
    MutationEvent, MutationFieldValue, MutationLimit, MutationPhase, OrmBackend, PoolProvider,
    PredicateUpdateOutcome, SearchableEntity, SqlDialect, SqlValue, TransactionMode, UpsertOutcome,
    WriteBackend, WriteInputContext, bulk_write_targets, composite_key_id, core::WriteEnd,
    delete_search_document_on, mutation_changes_for_entity, similar_search_candidate_limit,
    upsert_search_document_on, with_repository_read_visibility,
};
use crate::db::Database;
use crate::graphql::errors::{
    MutationOutcomeTracker, OrmErrorCode, OrmPublicError, sqlx_error_from_graphql,
    sqlx_error_from_public,
};
use crate::graphql::subscriptions::{
    __ChangedCompanionSource, __ChangedCompanionTarget, ChangedCompanion, SubscriptionEvent,
};
use std::any::Any;
use std::borrow::Cow;
use std::collections::HashSet;
use std::future::Future;

fn runtime_error(message: impl Into<String>) -> sqlx::Error {
    sqlx::Error::Protocol(message.into())
}

/// Convert a SQL Server `BIGINT` scope identity into the entity's exact Rust
/// primary key type (`i16`, `i32`, or `i64`), failing closed on overflow.
#[doc(hidden)]
pub fn __convert_mssql_identity<K>(value: i64) -> crate::Result<K>
where
    K: TryFrom<i64>,
    K::Error: std::fmt::Display,
{
    K::try_from(value).map_err(|error| {
        runtime_error(format!(
            "SQL Server IDENTITY value {value} does not fit into target primary key type: {error}"
        ))
    })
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

#[cfg(test)]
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
    const __GOM_SELECT_BY_ID_SQL: &'static str;
    const __GOM_SELECT_BY_ID_CREATED_SQL: &'static str;
    const __GOM_SELECT_BY_ID_FOR_UPDATE_SQL: &'static str;
    const __GOM_DELETE_BY_ID_SQL: &'static str;
    const __GOM_PK_PREDICATE_SQL: &'static str;
    const __GOM_UPDATE_PREFIX_SQL: &'static str;
    const __GOM_UPDATE_WHERE_BASE_SQL: &'static str;
    const __GOM_UPDATE_WHERE_SQL: &'static str;
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
    const __GOM_MANAGED_VERSION_COLUMN: Option<&'static str>;
    const __GOM_HAS_NOTIFY_HANDLER: bool;
    /// Whether inserts omit the primary key and read back SQL Server `SCOPE_IDENTITY()`.
    const __GOM_MSSQL_IDENTITY: bool = false;
    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_UPDATE_FIELDS: &'static [GeneratedUpdateField<Self::UpdateInput>];

    fn __gom_pk_ref(&self) -> &Self::Id;

    fn __gom_bind_id(id: &Self::Id) -> SqlValue;

    fn __gom_id_string(id: &Self::Id) -> String;

    fn __gom_identity_id_from_i64(_value: i64) -> crate::Result<Self::Id> {
        Err(runtime_error(
            "SQL Server IDENTITY primary key conversion is not enabled for this entity",
        ))
    }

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

    /// [`Self::__gom_queue_change`] for a write that knows the row's
    /// before-image and, for updates, the changed SQL columns. An update that
    /// moves a propagated relation also queues the commit-witnessed
    /// invalidation of its former target, and same-table companions use
    /// `changed_columns` to skip unmapped updates. The default ignores
    /// `before` and `changed_columns`.
    fn __gom_queue_change_with_before<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        before: Option<&'a Self>,
        entity: &'a Self,
        changed_columns: Option<&'a [&'static str]>,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a {
        let _ = (before, changed_columns);
        Self::__gom_queue_change(hook_ctx, action, entity)
    }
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

pub(super) async fn fetch_by_bound_id<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: SqlValue,
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    if hook_ctx.transaction_mode() == TransactionMode::ReadSnapshot {
        return hook_ctx.__gom_read_snapshot_key::<T>(&[key]).await;
    }
    let sql = match lock_mode {
        RowLockMode::None => T::__GOM_SELECT_BY_ID_SQL,
        RowLockMode::CreatedRowReadback => T::__GOM_SELECT_BY_ID_CREATED_SQL,
        RowLockMode::ForUpdate => T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL,
    };
    let values = [key];
    let rows = hook_ctx.fetch_rows(sql, &values).await?;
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
        let before_id = if T::__GOM_MSSQL_IDENTITY {
            String::new()
        } else {
            T::__gom_id_string(&created_pk)
        };

        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: before_id,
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

        let created_pk = if T::__GOM_MSSQL_IDENTITY {
            let raw_identity = hook_ctx
                .__insert_mssql_identity(T::__GOM_INSERT_SQL, &bind_values)
                .await?;
            T::__gom_identity_id_from_i64(raw_identity)?
        } else {
            hook_ctx.execute(T::__GOM_INSERT_SQL, &bind_values).await?;
            created_pk
        };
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
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            hook_ctx,
            ChangeAction::Created,
            None,
            Some(&entity),
            None,
        )?;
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
    let entity = insert_in_context::<T, B>(&mut hook_ctx, input).await;
    hook_ctx
        .finish_write(entity.map(WriteEnd::Commit), None, std::convert::identity)
        .await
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
    let written = async {
        let mut entities = Vec::with_capacity(inputs.len());
        for input in inputs {
            entities.push(insert_in_context::<T, B>(&mut hook_ctx, input).await?);
        }
        Ok(WriteEnd::Commit(entities))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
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

    let raw_sql = format!(
        "{}{}{}",
        T::__GOM_UPDATE_PREFIX_SQL,
        set_clauses.join(", "),
        T::__GOM_UPDATE_WHERE_SQL,
    );
    let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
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
    <T as GeneratedWriteConfig>::__gom_note_relation_write(
        hook_ctx,
        ChangeAction::Updated,
        Some(&current_entity),
        Some(&entity),
        Some(&changed_fields),
    )?;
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

    T::__gom_queue_change_with_before(
        hook_ctx,
        ChangeAction::Updated,
        Some(&current_entity),
        &entity,
        Some(changed_fields.as_slice()),
    )
    .await?;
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
    let entity = update_by_id_body::<T, B>(&mut hook_ctx, id, input, false).await;
    let end = entity.map(|entity| match entity {
        Some(_) => WriteEnd::Commit(entity),
        None => WriteEnd::Rollback(None),
    });
    hook_ctx
        .finish_write(end, None, std::convert::identity)
        .await
}

struct BulkUpdateRowPlan {
    sql: String,
    values: Vec<SqlValue>,
    changed_fields: Vec<&'static str>,
    changes: Vec<MutationFieldValue>,
}

fn build_bulk_update_plan<T, B>(input: &T::UpdateInput) -> crate::Result<BulkUpdateRowPlan>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B>,
{
    let (set_clauses, changed_fields, values) = T::__gom_build_update_assignments(input)?;
    if set_clauses.is_empty() {
        return Err(runtime_error("No fields to update"));
    }
    let changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
    let raw_sql = format!(
        "{}{}{}",
        T::__GOM_UPDATE_PREFIX_SQL,
        set_clauses.join(", "),
        T::__GOM_UPDATE_WHERE_SQL,
    );
    let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1).into_owned();
    Ok(BulkUpdateRowPlan {
        sql,
        values,
        changed_fields,
        changes,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_bulk_update_rows<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    write_entity: &GeneratedWriteEntity,
    request: Option<__GeneratedWriteRequestAuthority<'_, '_>>,
    access_surface: EntityAccessSurface,
    outcome: Option<&MutationOutcomeTracker>,
    matched_entities: Vec<T>,
    row_plans: Vec<BulkUpdateRowPlan>,
    collect_committed_rows: bool,
) -> crate::Result<(i64, Vec<T>)>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let graphql_ctx = request.map(|(ctx, _)| ctx);
    for entity in &matched_entities {
        entity.__gom_require_version_headroom()?;
    }
    for (entity, plan) in matched_entities.iter().zip(&row_plans) {
        hook_ctx
            .__run_generated_write_hook(
                write_entity,
                request,
                MutationPhase::Before,
                ChangeAction::Updated,
                T::__gom_id_string(entity.__gom_pk_ref()),
                plan.changes.clone(),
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
    for (entity, plan) in matched_entities.iter().zip(&row_plans) {
        let mut row_values = plan.values.clone();
        row_values.push(T::__gom_bind_id(entity.__gom_pk_ref()));
        let result = hook_ctx.execute(&plan.sql, &row_values).await?;
        if B::rows_affected(&result) != 1 {
            return Err(runtime_error(
                "authorized bulk update did not affect an exact locked row",
            ));
        }
        affected = affected
            .checked_add(1)
            .ok_or_else(|| runtime_error("bulk update affected-row count overflow"))?;
    }

    // Record every row's origin before any `After` hook can write another
    // matched row.
    for (previous, plan) in matched_entities.iter().zip(&row_plans) {
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            hook_ctx,
            ChangeAction::Updated,
            Some(previous),
            None,
            Some(&plan.changed_fields),
        )?;
    }
    let mut committed_rows = Vec::new();
    for (previous, plan) in matched_entities.into_iter().zip(row_plans) {
        let entity = fetch_by_bound_id::<T, B>(
            hook_ctx,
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
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            hook_ctx,
            ChangeAction::Updated,
            Some(&previous),
            Some(&entity),
            Some(&plan.changed_fields),
        )?;
        hook_ctx
            .__run_generated_write_hook(
                write_entity,
                request,
                MutationPhase::After,
                ChangeAction::Updated,
                T::__gom_id_string(entity.__gom_pk_ref()),
                plan.changes,
                Some(previous.__gom_capture_state()?),
                Some(entity.__gom_capture_state()?),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let columns = Some(plan.changed_fields.as_slice());
        let queued = if let Some(ctx) = graphql_ctx {
            T::__gom_queue_request(
                ctx,
                hook_ctx,
                ChangeAction::Updated,
                Some(&previous),
                &entity,
                columns,
            )
            .await?
        } else {
            false
        };
        if !queued {
            T::__gom_queue_change_with_before(
                hook_ctx,
                ChangeAction::Updated,
                Some(&previous),
                &entity,
                columns,
            )
            .await?;
        }
        if collect_committed_rows {
            committed_rows.push(entity);
        }
    }

    Ok((affected, committed_rows))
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

            row_plans.push(build_bulk_update_plan::<T, B>(&input)?);
        }

        let write_entity = GeneratedWriteEntity::of::<T>();
        let (affected, _) = execute_bulk_update_rows::<T, B>(
            hook_ctx,
            &write_entity,
            None,
            EntityAccessSurface::Repository,
            None,
            matched_entities,
            row_plans,
            false,
        )
        .await?;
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

    let mut hook_ctx = MutationContext::<B>::begin_generated(
        db,
        TransactionMode::StateMachine,
        auth_context,
        super::write_pipeline::sqlite_no_wait(graphql_ctx),
    )
    .await?;
    let written = async {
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
            return Ok(WriteEnd::Rollback((0, Vec::new())));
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
                        T::entity_name(),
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
                    let mut write_ctx = WriteInputContext::repository_in_transaction(
                        T::entity_name(),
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
                T::authorize_repository_update_fields(
                    db,
                    existing,
                    &input as &(dyn Any + Send + Sync),
                )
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
            row_plans.push(build_bulk_update_plan::<T, B>(&input)?);
        }

        let (affected, committed_rows) = execute_bulk_update_rows::<T, B>(
            &mut hook_ctx,
            &write_entity,
            request,
            access_surface,
            outcome,
            matched_entities,
            row_plans,
            notification_rows.is_some(),
        )
        .await?;

        Ok(WriteEnd::Commit((affected, committed_rows)))
    }
    .await;
    let (affected, committed_rows) = hook_ctx
        .finish_write(written, outcome, std::convert::identity)
        .await?;
    if let Some(rows) = notification_rows {
        rows.extend(committed_rows);
    }
    Ok(affected)
}

// The original row remains the hook, notification and ordinary propagation
// image. Only the private proof needs the exact row after all Before hooks,
// immediately before each DELETE. Never reconstruct it after key reuse.
pub(super) async fn private_delete_image<T, B>(
    tx: &mut MutationContext<'_, B>,
    locking_sql: &str,
    values: &[SqlValue],
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: Entity + FromSqlRow<B>,
{
    if !T::__GOM_PRIVATE_DELETE {
        return Ok(None);
    }
    let rows = tx.fetch_rows(locking_sql, values).await?;
    match rows.as_slice() {
        [row] => {
            let image = T::from_row(row)?;
            Ok(image.__gom_delete_storage_matches(row).then_some(image))
        }
        _ => Ok(None),
    }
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

    let values = [T::__gom_bind_id(id)];
    let image =
        private_delete_image::<T, B>(hook_ctx, T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL, &values)
            .await?;
    let result = hook_ctx.execute(T::__GOM_DELETE_BY_ID_SQL, &values).await?;
    if B::rows_affected(&result) != 1 {
        return Err(runtime_error(
            "authorized delete did not affect the exact locked row",
        ));
    }
    <T as GeneratedWriteConfig>::__gom_note_relation_write(
        hook_ctx,
        ChangeAction::Deleted,
        Some(&entity),
        None,
        None,
    )?;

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

    T::__gom_queue_change_with_before(
        hook_ctx,
        ChangeAction::Deleted,
        image.as_ref(),
        &entity,
        None,
    )
    .await?;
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
    let deleted = delete_by_id_body::<T, B>(&mut hook_ctx, id, false).await;
    let end = deleted.map(|deleted| {
        if deleted {
            WriteEnd::Commit(true)
        } else {
            WriteEnd::Rollback(false)
        }
    });
    hook_ctx
        .finish_write(end, None, std::convert::identity)
        .await
}

async fn execute_bulk_delete_rows<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    write_entity: &GeneratedWriteEntity,
    request: Option<__GeneratedWriteRequestAuthority<'_, '_>>,
    outcome: Option<&MutationOutcomeTracker>,
    matched_entities: &[T],
) -> crate::Result<i64>
where
    B: WriteBackend,
    T: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    for entity in matched_entities {
        hook_ctx
            .__run_generated_write_hook(
                write_entity,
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

    if let Some(outcome) = outcome {
        outcome.write_attempted();
    }
    let mut deleted = 0_i64;
    let mut images = Vec::new();
    for entity in matched_entities {
        let values = [T::__gom_bind_id(entity.__gom_pk_ref())];
        if T::__GOM_PRIVATE_DELETE {
            images.push(
                private_delete_image::<T, B>(
                    hook_ctx,
                    T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL,
                    &values,
                )
                .await?,
            );
        }
        let result = hook_ctx.execute(T::__GOM_DELETE_BY_ID_SQL, &values).await?;
        if B::rows_affected(&result) != 1 {
            return Err(runtime_error(
                "authorized bulk delete did not affect an exact locked row",
            ));
        }
        deleted = deleted
            .checked_add(1)
            .ok_or_else(|| runtime_error("bulk delete affected-row count overflow"))?;
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            hook_ctx,
            ChangeAction::Deleted,
            Some(entity),
            None,
            None,
        )?;
    }

    for (index, entity) in matched_entities.iter().enumerate() {
        let image = images.get(index).and_then(Option::as_ref);
        hook_ctx
            .__run_generated_write_hook(
                write_entity,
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
        if let Some((ctx, _)) = request
            && T::__gom_queue_request(ctx, hook_ctx, ChangeAction::Deleted, image, entity, None)
                .await?
        {
            continue;
        }
        T::__gom_queue_change_with_before(hook_ctx, ChangeAction::Deleted, image, entity, None)
            .await?;
    }

    Ok(deleted)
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

        let write_entity = GeneratedWriteEntity::of::<T>();
        execute_bulk_delete_rows::<T, B>(hook_ctx, &write_entity, None, None, &matched_entities)
            .await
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
    let mut hook_ctx = MutationContext::<B>::begin_generated(
        db,
        TransactionMode::StateMachine,
        auth_context,
        super::write_pipeline::sqlite_no_wait(graphql_ctx),
    )
    .await?;
    let written = async {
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
            return Ok(WriteEnd::Rollback((0, Vec::new())));
        }

        let deleted = execute_bulk_delete_rows::<T, B>(
            &mut hook_ctx,
            &write_entity,
            request,
            outcome,
            &matched_entities,
        )
        .await?;

        Ok(WriteEnd::Commit((deleted, matched_entities)))
    }
    .await;
    let (deleted, matched_entities) = hook_ctx
        .finish_write(written, outcome, std::convert::identity)
        .await?;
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
    let written = async {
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

        let mut images = Vec::new();
        if !existing_entities.is_empty() {
            for entity in &existing_entities {
                let values = [T::__gom_bind_id(entity.__gom_pk_ref())];
                if T::__GOM_PRIVATE_DELETE {
                    images.push(
                        private_delete_image::<T, B>(
                            &mut hook_ctx,
                            T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL,
                            &values,
                        )
                        .await?,
                    );
                }
                let result = hook_ctx.execute(T::__GOM_DELETE_BY_ID_SQL, &values).await?;
                if B::rows_affected(&result) != 1 {
                    return Err(runtime_error(
                        "replace_all did not delete an exact locked row",
                    ));
                }
                <T as GeneratedWriteConfig>::__gom_note_relation_write(
                    &mut hook_ctx,
                    ChangeAction::Deleted,
                    Some(entity),
                    None,
                    None,
                )?;
            }
        }

        for (index, entity) in existing_entities.iter().enumerate() {
            let image = images.get(index).and_then(Option::as_ref);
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
            T::__gom_queue_change_with_before(
                &mut hook_ctx,
                ChangeAction::Deleted,
                image,
                entity,
                None,
            )
            .await?;
        }

        let mut inserted = Vec::with_capacity(inputs.len());
        for input in inputs {
            inserted.push(insert_in_context::<T, B>(&mut hook_ctx, input).await?);
        }

        Ok(WriteEnd::Commit(inserted))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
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

fn require_composite_repository_write_policy<B: OrmBackend>(db: &Database<B>) -> crate::Result<()> {
    if db.entity_policy().is_none() {
        return Err(runtime_error(
            "composite repository mutations require an explicit entity policy provider",
        ));
    }
    Ok(())
}

/// Entity-specific accessors for repository upserts (single-key and composite-key).
#[doc(hidden)]
pub trait GeneratedUpsertRepository:
    Entity + DatabaseEntity + DatabaseRls + Clone + Send + Sync + 'static
where
    Self::RepoBackend: WriteBackend,
{
    type RepoBackend: WriteBackend;
    type CreateInput: Clone + Send + Sync + 'static;

    const __GOM_UPSERT_REQUIRE_COMPOSITE_POLICY: bool;
    const __GOM_UPSERT_SELECT_SQL: &'static str;
    const __GOM_UPSERT_SQL: &'static str;
    const __GOM_UPSERT_KEY_COLUMNS: &'static [&'static str];
    const __GOM_UPSERT_INSERT_COLUMNS: &'static [&'static str];
    const __GOM_UPSERT_INSERT_VALUES: &'static [&'static str];
    const __GOM_UPSERT_CONFLICT_COLUMNS: &'static [&'static str];
    /// Conflict columns that SQL Server compares with the bind itself.
    const __GOM_UPSERT_BOUND_COLUMNS: &'static [&'static str] = &[];
    /// Unquoted SQL assignment names, independent of hook value bindings.
    const __GOM_UPSERT_EXPLICIT_COLUMNS: &'static [&'static str];
    const __GOM_UPSERT_UPDATE_COLUMNS: &'static [&'static str];
    const __GOM_UPSERT_MANAGED_VERSION_COLUMN: Option<&'static str>;
    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
    const __GOM_UPSERT_CHANGE_FIELDS: &'static [&'static str];

    fn __gom_upsert_validate_input(input: &Self::CreateInput) -> crate::Result<()>;

    /// Refuse create values the declared column types cannot hold, before the
    /// upsert input transform runs.
    fn __gom_upsert_validate_temporal_input(input: &Self::CreateInput) -> crate::Result<()>;

    fn __gom_upsert_key_values(input: &Self::CreateInput) -> crate::Result<Vec<SqlValue>>;

    fn __gom_upsert_clock() -> Option<&'static str>;

    fn __gom_prepare_upsert(input: &Self::CreateInput) -> crate::Result<(String, Vec<SqlValue>)>;

    fn __gom_upsert_update_change_binds(input: &Self::CreateInput) -> crate::Result<Vec<SqlValue>>;

    fn __gom_upsert_entity_id(&self) -> String;

    fn __gom_upsert_capture_state(&self) -> crate::Result<EntityState>;

    fn __gom_upsert_require_version_headroom(&self) -> crate::Result<()>;

    fn __gom_upsert_require_version_advanced(
        previous: Option<&Self>,
        current: &Self,
    ) -> crate::Result<()>;

    fn __gom_upsert_queue_change<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        entity: &'a Self,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a;

    /// [`Self::__gom_upsert_queue_change`] with the existing row's
    /// before-image and, for updates, the changed SQL columns. The default
    /// ignores `before` and `changed_columns`.
    fn __gom_upsert_queue_change_with_before<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        before: Option<&'a Self>,
        entity: &'a Self,
        changed_columns: Option<&'a [&'static str]>,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a {
        let _ = (before, changed_columns);
        Self::__gom_upsert_queue_change(hook_ctx, action, entity)
    }

    /// [`GeneratedWriteConfig::__gom_note_relation_write`] for a repository
    /// upsert. The default records nothing.
    fn __gom_upsert_note_relation_write(
        hook_ctx: &mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        before: Option<&Self>,
        after: Option<&Self>,
        changed_columns: Option<&[&'static str]>,
    ) -> crate::Result<()> {
        let _ = (hook_ctx, action, before, after, changed_columns);
        Ok(())
    }
}

/// Fetch a single row by bound upsert conflict-key values inside a mutation transaction.
#[doc(hidden)]
pub async fn __fetch_by_upsert_key<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    bind_values: &[SqlValue],
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    fetch_by_upsert_key::<T, B>(hook_ctx, bind_values).await
}

/// Fetch a single row by upsert conflict-key input inside a mutation transaction.
#[doc(hidden)]
pub async fn __fetch_by_upsert<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    input: &T::CreateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    fetch_by_upsert::<T, B>(hook_ctx, input).await
}

/// Fetch a single row and its named conflict-key binds for `GeneratedUpsertLookup`.
#[doc(hidden)]
pub async fn __upsert_lookup<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    input: &T::CreateInput,
) -> crate::Result<(Option<T>, Vec<(&'static str, SqlValue)>)>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let bind_values = T::__gom_upsert_key_values(input)?;
    let row = fetch_by_upsert_key::<T, B>(hook_ctx, &bind_values).await?;
    let key = T::__GOM_UPSERT_KEY_COLUMNS
        .iter()
        .copied()
        .zip(bind_values)
        .collect();
    Ok((row, key))
}

async fn fetch_by_upsert_key<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    bind_values: &[SqlValue],
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let rows = hook_ctx
        .fetch_rows(T::__GOM_UPSERT_SELECT_SQL, bind_values)
        .await?;
    rows.first().map(T::from_row).transpose()
}

pub(super) async fn fetch_by_upsert<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    input: &T::CreateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let bind_values = T::__gom_upsert_key_values(input)?;
    fetch_by_upsert_key::<T, B>(hook_ctx, &bind_values).await
}

/// Upsert a single row inside an existing [`MutationContext`] after `before_upsert`.
#[doc(hidden)]
pub async fn __upsert_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    input: T::CreateInput,
) -> crate::Result<UpsertOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    upsert_in_context::<T, B>(hook_ctx, input).await
}

async fn upsert_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    input: T::CreateInput,
) -> crate::Result<UpsertOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<UpsertOutcome<T>> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        hook_ctx.require_state_machine("upsert")?;
        let db = hook_ctx.__policy();
        if T::__GOM_UPSERT_REQUIRE_COMPOSITE_POLICY {
            require_composite_repository_write_policy(&db)?;
        }
        T::__gom_upsert_validate_input(&input)?;
        let current_entity = fetch_by_upsert::<T, B>(hook_ctx, &input).await?;
        if let Some(current_entity) = current_entity.as_ref() {
            db.ensure_writable_row(
                None,
                T::entity_name(),
                T::metadata().write_policy,
                EntityAccessSurface::Repository,
                current_entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }
        __apply_repository_upsert_fields::<B, T::CreateInput>(
            &db,
            T::entity_name(),
            current_entity
                .as_ref()
                .map(|entity| entity as &(dyn Any + Send + Sync)),
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;

        let (created_pk_id, bind_values) = T::__gom_prepare_upsert(&input)?;
        let action = if current_entity.is_some() {
            ChangeAction::Updated
        } else {
            ChangeAction::Created
        };
        let before_state = current_entity
            .as_ref()
            .map(T::__gom_upsert_capture_state)
            .transpose()?;
        let event_id = current_entity
            .as_ref()
            .map(T::__gom_upsert_entity_id)
            .unwrap_or(created_pk_id);
        let lookup_input = input.clone();
        let sql = T::__GOM_UPSERT_SQL;
        let mutation_changes = if action == ChangeAction::Updated {
            let change_binds = T::__gom_upsert_update_change_binds(&input)?;
            mutation_changes_for_entity::<T>(T::__GOM_UPSERT_CHANGE_FIELDS, &change_binds)
        } else {
            mutation_changes_for_entity::<T>(T::__GOM_CREATE_MUTATION_FIELDS, &bind_values)
        };

        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: mutation_changes.clone(),
                    before_state: before_state.clone(),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;

        if let Some(current_entity) = current_entity.as_ref() {
            current_entity.__gom_upsert_require_version_headroom()?;
        }
        hook_ctx.execute(sql, &bind_values).await?;
        let entity = fetch_by_upsert::<T, B>(hook_ctx, &lookup_input)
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
        T::__gom_upsert_require_version_advanced(current_entity.as_ref(), &entity)?;
        T::__gom_upsert_note_relation_write(
            hook_ctx,
            action,
            current_entity.as_ref(),
            Some(&entity),
            Some(T::__GOM_UPSERT_EXPLICIT_COLUMNS),
        )?;
        let after_state = Some(entity.__gom_upsert_capture_state()?);

        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: entity.__gom_upsert_entity_id(),
                    changes: mutation_changes,
                    before_state,
                    after_state,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;

        T::__gom_upsert_queue_change_with_before(
            hook_ctx,
            action,
            current_entity.as_ref(),
            &entity,
            (action == ChangeAction::Updated).then_some(T::__GOM_UPSERT_EXPLICIT_COLUMNS),
        )
        .await?;
        Ok(UpsertOutcome { action, entity })
    }
    .await;
    tracker.finish(&result);
    result
}

/// Upsert a single row inside a [`MutationContext`], running `before_upsert_with_context`.
#[doc(hidden)]
pub async fn __upsert_in_mutation_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    mut input: T::CreateInput,
) -> crate::Result<UpsertOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
{
    hook_ctx.require_state_machine("upsert")?;
    let db = hook_ctx.__policy();
    {
        T::__gom_upsert_validate_temporal_input(&input)?;
        let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
        db.run_before_upsert_with_context(
            &mut write_ctx,
            &mut input as &mut (dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?;
    }
    upsert_in_context::<T, B>(hook_ctx, input).await
}

/// Upsert a single row in a standalone state-machine transaction.
#[doc(hidden)]
pub async fn __upsert<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    mut input: T::CreateInput,
) -> crate::Result<UpsertOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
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
    let written = async {
        {
            T::__gom_upsert_validate_temporal_input(&input)?;
            let mut write_ctx =
                WriteInputContext::repository_in_transaction(T::entity_name(), &mut hook_ctx);
            db.run_before_upsert_with_context(
                &mut write_ctx,
                &mut input as &mut (dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        }
        let outcome = upsert_in_context::<T, B>(&mut hook_ctx, input).await?;
        Ok(WriteEnd::Commit(outcome))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
}

/// Upsert multiple rows in one state-machine transaction.
#[doc(hidden)]
pub async fn __upsert_many<T, B, I>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    inputs: I,
) -> crate::Result<Vec<UpsertOutcome<T>>>
where
    B: WriteBackend,
    I: IntoIterator<Item = T::CreateInput>,
    T: GeneratedUpsertRepository<RepoBackend = B> + FromSqlRow<B>,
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

    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let written = async {
        let mut outcomes = Vec::with_capacity(inputs.len());
        for mut input in inputs {
            {
                T::__gom_upsert_validate_temporal_input(&input)?;
                let mut write_ctx =
                    WriteInputContext::repository_in_transaction(T::entity_name(), &mut hook_ctx);
                db.run_before_upsert_with_context(
                    &mut write_ctx,
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            outcomes.push(upsert_in_context::<T, B>(&mut hook_ctx, input).await?);
        }
        Ok(WriteEnd::Commit(outcomes))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
}

/// Entity-specific accessors for versioned compare-and-swap updates.
#[doc(hidden)]
pub trait GeneratedCompareAndSwapRepository: GeneratedSingleKeyRepository + DatabaseSchema
where
    Self::RepoBackend: WriteBackend,
{
    const __GOM_CAS_VERSION_COLUMN: &'static str;
    const __GOM_CAS_TABLE_SQL: &'static str;
    const __GOM_CAS_PK_COLUMN_SQL: &'static str;
    const __GOM_CAS_VERSION_COLUMN_SQL: &'static str;
    const __GOM_CAS_OUTPUT_COLUMNS_SQL: &'static str;

    fn __gom_cas_build_assignments(
        input: &Self::UpdateInput,
    ) -> crate::Result<(Vec<String>, Vec<&'static str>, Vec<SqlValue>)>;
}

async fn cas_begin_savepoint<B: WriteBackend>(
    hook_ctx: &mut MutationContext<'_, B>,
) -> crate::Result<()> {
    if B::DIALECT == DatabaseBackend::Mssql {
        hook_ctx
            .execute("SAVE TRANSACTION graphql_orm_cas", &[])
            .await?;
    } else {
        hook_ctx.execute("SAVEPOINT graphql_orm_cas", &[]).await?;
    }
    Ok(())
}

async fn cas_rollback_savepoint<B: WriteBackend>(
    hook_ctx: &mut MutationContext<'_, B>,
) -> crate::Result<()> {
    if B::DIALECT == DatabaseBackend::Mssql {
        hook_ctx
            .execute("ROLLBACK TRANSACTION graphql_orm_cas", &[])
            .await?;
    } else {
        hook_ctx
            .execute("ROLLBACK TO SAVEPOINT graphql_orm_cas", &[])
            .await?;
        hook_ctx
            .execute("RELEASE SAVEPOINT graphql_orm_cas", &[])
            .await?;
    }
    Ok(())
}

async fn cas_abort_savepoint<B: WriteBackend>(hook_ctx: &mut MutationContext<'_, B>) {
    if B::DIALECT == DatabaseBackend::Mssql {
        let _ = hook_ctx
            .execute("ROLLBACK TRANSACTION graphql_orm_cas", &[])
            .await;
    } else {
        let _ = hook_ctx
            .execute("ROLLBACK TO SAVEPOINT graphql_orm_cas", &[])
            .await;
        let _ = hook_ctx
            .execute("RELEASE SAVEPOINT graphql_orm_cas", &[])
            .await;
    }
}

async fn cas_release_savepoint<B: WriteBackend>(
    hook_ctx: &mut MutationContext<'_, B>,
) -> crate::Result<()> {
    if B::DIALECT != DatabaseBackend::Mssql {
        hook_ctx
            .execute("RELEASE SAVEPOINT graphql_orm_cas", &[])
            .await?;
    }
    Ok(())
}

/// Compare-and-swap update inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __compare_and_swap_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    expected_version: i64,
    expected: T::WhereInput,
    input: T::UpdateInput,
) -> crate::Result<ConditionalUpdateOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedCompareAndSwapRepository<RepoBackend = B> + FromSqlRow<B>,
{
    compare_and_swap_in_context::<T, B>(hook_ctx, id, expected_version, expected, input).await
}

async fn compare_and_swap_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    id: &T::Id,
    expected_version: i64,
    expected: T::WhereInput,
    mut input: T::UpdateInput,
) -> crate::Result<ConditionalUpdateOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedCompareAndSwapRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<ConditionalUpdateOutcome<T>> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_update_input(&input)?;
        cas_begin_savepoint(hook_ctx).await?;
        let cas_result: crate::Result<ConditionalUpdateOutcome<T>> = async {
            let current_entity =
                fetch_by_bound_id::<T, B>(hook_ctx, T::__gom_bind_id(id), RowLockMode::ForUpdate)
                    .await?;
            let db = hook_ctx.__policy();
            if let Some(ref current) = current_entity {
                db.ensure_writable_row(
                    None,
                    T::entity_name(),
                    T::metadata().write_policy,
                    EntityAccessSurface::Repository,
                    current as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            {
                let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
                db.run_before_update_with_context(
                    &mut write_ctx,
                    current_entity
                        .as_ref()
                        .map(|entity| entity as &(dyn Any + Send + Sync)),
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            }
            let existing = current_entity
                .as_ref()
                .map(|entity| entity as &(dyn Any + Send + Sync));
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

            let dialect = B::DIALECT;
            let quoted_version_column = T::__GOM_CAS_VERSION_COLUMN_SQL;
            let quoted_table = T::__GOM_CAS_TABLE_SQL;
            let quoted_pk = T::__GOM_CAS_PK_COLUMN_SQL;
            let (set_clauses, changed_fields, mut values) = T::__gom_cas_build_assignments(&input)?;
            let before_state = current_entity
                .as_ref()
                .map(T::__gom_capture_state)
                .transpose()?;
            let mutation_changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
            let expected_clause = if expected.is_empty() {
                None
            } else {
                let query = EntityQuery::<T, B>::new().filter(&expected);
                let (delete_sql, expected_values) = query.try_build_delete_sql()?;
                let clause = delete_sql
                    .split_once(" WHERE ")
                    .map(|(_, clause)| clause.to_string())
                    .ok_or_else(|| runtime_error("expected predicates produced empty SQL"))?;
                Some((clause, expected_values))
            };
            let pk_placeholder = dialect.placeholder(values.len() + 1);
            values.push(T::__gom_bind_id(id));
            let version_placeholder = dialect.placeholder(values.len() + 1);
            values.push(SqlValue::Int(expected_version));
            let mut predicates = vec![
                format!("{quoted_pk} = {pk_placeholder}"),
                format!("{quoted_version_column} = {version_placeholder}"),
                format!("{quoted_version_column} < {}", i64::MAX),
            ];
            if let Some((clause, expected_values)) = expected_clause {
                predicates.push(dialect.normalize_sql(&clause, values.len() + 1));
                values.extend(expected_values);
            }
            let raw_sql = if dialect == DatabaseBackend::Mssql {
                let output_columns = T::__GOM_CAS_OUTPUT_COLUMNS_SQL;
                let update = format!(
                    "UPDATE {quoted_table} SET {} WHERE {}",
                    set_clauses.join(", "),
                    predicates.join(" AND "),
                );
                match expected_version.checked_add(1) {
                    Some(written_version) => {
                        values.push(T::__gom_bind_id(id));
                        values.push(SqlValue::Int(written_version));
                        format!(
                            "{update}; IF @@ROWCOUNT = 1 SELECT {output_columns} FROM {quoted_table} \
                             WHERE {quoted_pk} = ? AND {quoted_version_column} = ?",
                        )
                    }
                    None => update,
                }
            } else {
                format!(
                    "UPDATE {quoted_table} SET {} WHERE {} RETURNING {}",
                    set_clauses.join(", "),
                    predicates.join(" AND "),
                    T::__GOM_CAS_OUTPUT_COLUMNS_SQL,
                )
            };
            let sql = dialect.normalize_sql_cow(&raw_sql, 1);
            let rows = hook_ctx.fetch_rows(&sql, &values).await?;
            if !rows.is_empty() {
                hook_ctx.__note_write();
            }
            if rows.len() > 1 {
                return Err(runtime_error("conditional update affected more than one row"));
            }
            let Some(row) = rows.first() else {
                cas_rollback_savepoint(hook_ctx).await?;
                return if fetch_by_bound_id::<T, B>(
                    hook_ctx,
                    T::__gom_bind_id(id),
                    RowLockMode::ForUpdate,
                )
                .await?
                .is_some()
                {
                    Ok(ConditionalUpdateOutcome::Conflict)
                } else {
                    Ok(ConditionalUpdateOutcome::NotFound)
                };
            };
            let entity = T::from_row(row)?;
            if let Err(error) = hook_ctx
                .__ensure_written_row(
                    None,
                    T::entity_name(),
                    T::metadata().write_policy,
                    EntityAccessSurface::Repository,
                    &entity as &(dyn Any + Send + Sync),
                )
                .await
            {
                return Err(sqlx_error_from_graphql(error));
            }
            <T as GeneratedWriteConfig>::__gom_note_relation_write(
                hook_ctx,
                ChangeAction::Updated,
                current_entity.as_ref(),
                Some(&entity),
                Some(&changed_fields),
            )?;
            let entity_id = T::__gom_id_string(entity.__gom_pk_ref());
            hook_ctx
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Updated,
                        entity_name: T::entity_name(),
                        table_name: T::TABLE_NAME,
                        metadata: T::metadata(),
                        id: entity_id.clone(),
                        changes: mutation_changes.clone(),
                        before_state: before_state.clone(),
                        after_state: None,
                    },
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
                        id: entity_id,
                        changes: mutation_changes,
                        before_state,
                        after_state: Some(entity.__gom_capture_state()?),
                    },
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
            T::__gom_queue_change_with_before(
                hook_ctx,
                ChangeAction::Updated,
                current_entity.as_ref(),
                &entity,
                Some(changed_fields.as_slice()),
            )
            .await?;
            cas_release_savepoint(hook_ctx).await?;
            Ok(ConditionalUpdateOutcome::Updated(entity))
        }
        .await;
        if cas_result.is_err() {
            cas_abort_savepoint(hook_ctx).await;
        }
        cas_result
    }
    .await;
    tracker.finish(&result);
    result
}

/// Compare-and-swap update in a standalone transaction.
#[doc(hidden)]
pub async fn __compare_and_swap<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    id: &T::Id,
    expected_version: i64,
    expected: T::WhereInput,
    input: T::UpdateInput,
) -> crate::Result<ConditionalUpdateOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedCompareAndSwapRepository<RepoBackend = B> + FromSqlRow<B>,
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
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let outcome =
        compare_and_swap_in_context::<T, B>(&mut hook_ctx, id, expected_version, expected, input)
            .await;
    hook_ctx
        .finish_write(outcome.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Entity-specific accessors for append-only repositories (single-key and composite-key).
#[doc(hidden)]
pub trait GeneratedAppendOnlyRepository:
    Entity + DatabaseEntity + DatabaseRls + Clone + Send + Sync + 'static
where
    Self::RepoBackend: WriteBackend,
{
    type RepoBackend: WriteBackend;
    type CreateInput: Send + Sync + 'static;

    const __GOM_INSERT_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_CREATED_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_FOR_UPDATE_SQL: &'static str;
    /// Whether inserts omit the primary key and read back SQL Server `SCOPE_IDENTITY()`.
    const __GOM_MSSQL_IDENTITY: bool = false;
    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];

    fn __gom_prepare_insert(
        input: &Self::CreateInput,
    ) -> crate::Result<(Vec<SqlValue>, String, Vec<SqlValue>)>;

    fn __gom_identity_key_from_i64(_value: i64) -> crate::Result<(Vec<SqlValue>, String)> {
        Err(runtime_error(
            "SQL Server IDENTITY primary key conversion is not enabled for this entity",
        ))
    }

    /// Refuse create values the declared column types cannot hold. Runs before
    /// and after the create input transform.
    fn __gom_validate_create_input(input: &Self::CreateInput) -> crate::Result<()>;

    fn __gom_capture_state(&self) -> crate::Result<EntityState>;

    fn __gom_queue_change<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        entity: &'a Self,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a;
}

/// Fetch one append-only row by bound primary-key values inside a mutation
/// transaction with `lock_mode`.
#[doc(hidden)]
pub async fn __append_only_fetch_by_id_locking<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    bound_key: &[SqlValue],
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedAppendOnlyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    append_only_fetch_by_id_locking::<T, B>(hook_ctx, bound_key, lock_mode).await
}

/// Fetch one just-created append-only row by owned bound primary-key values.
#[doc(hidden)]
pub async fn __append_only_fetch_created_by_key<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    bound_key: Vec<SqlValue>,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedAppendOnlyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    append_only_fetch_by_id_locking::<T, B>(hook_ctx, &bound_key, RowLockMode::CreatedRowReadback)
        .await
}

async fn append_only_fetch_by_id_locking<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    bound_key: &[SqlValue],
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedAppendOnlyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    if hook_ctx.transaction_mode() == TransactionMode::ReadSnapshot {
        return hook_ctx.__gom_read_snapshot_key::<T>(bound_key).await;
    }
    let primary_keys = <T as DatabaseEntity>::PRIMARY_KEYS;
    if bound_key.len() != primary_keys.len() {
        return Err(runtime_error(format!(
            "primary-key bind count mismatch for {}: expected {}, got {}",
            T::entity_name(),
            primary_keys.len(),
            bound_key.len(),
        )));
    }
    let sql = match lock_mode {
        RowLockMode::None => T::__GOM_SELECT_BY_KEY_SQL,
        RowLockMode::CreatedRowReadback => T::__GOM_SELECT_BY_KEY_CREATED_SQL,
        RowLockMode::ForUpdate => T::__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL,
    };
    let rows = hook_ctx.fetch_rows(sql, bound_key).await?;
    rows.first().map(T::from_row).transpose()
}

/// Insert one append-only row inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __append_only_insert_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    mut input: T::CreateInput,
) -> crate::Result<T>
where
    B: WriteBackend,
    T: GeneratedAppendOnlyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<T> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        {
            T::__gom_validate_create_input(&input)?;
            let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
            db.run_before_create_with_context(
                &mut write_ctx,
                &mut input as &mut (dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
            T::__gom_validate_create_input(&input)?;
        }
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;
        __apply_repository_create_fields::<B, T::CreateInput>(
            &db,
            T::entity_name(),
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;
        let (created_pk, created_key_id, bind_values) = T::__gom_prepare_insert(&input)?;
        let before_id = if T::__GOM_MSSQL_IDENTITY {
            String::new()
        } else {
            created_key_id.clone()
        };
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: before_id,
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
        let (created_pk, created_key_id) = if T::__GOM_MSSQL_IDENTITY {
            let raw_identity = hook_ctx
                .__insert_mssql_identity(T::__GOM_INSERT_SQL, &bind_values)
                .await?;
            T::__gom_identity_key_from_i64(raw_identity)?
        } else {
            hook_ctx.execute(T::__GOM_INSERT_SQL, &bind_values).await?;
            (created_pk, created_key_id)
        };
        let entity = append_only_fetch_by_id_locking::<T, B>(
            hook_ctx,
            &created_pk,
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
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: created_key_id,
                    changes: mutation_changes_for_entity::<T>(
                        T::__GOM_CREATE_MUTATION_FIELDS,
                        &bind_values,
                    ),
                    before_state: None,
                    after_state: Some(entity.__gom_capture_state()?),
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

/// Entity-specific accessors for composite-key mutable repositories.
#[doc(hidden)]
pub trait GeneratedCompositeKeyRepository:
    Entity + DatabaseEntity + DatabaseRls + Clone + Send + Sync + 'static
where
    Self::RepoBackend: WriteBackend,
{
    type RepoBackend: WriteBackend;
    type Key: Clone + Send + Sync + 'static;
    type CreateInput: Clone + Send + Sync + 'static;
    type UpdateInput: Clone + Send + Sync + 'static;
    type WhereInput: DatabaseFilter + Default + Clone + Send + Sync + 'static;

    const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::CreateInput>];
    const __GOM_UPDATE_FIELDS: &'static [GeneratedUpdateField<Self::UpdateInput>];
    const __GOM_COMPOSITE_INSERT_SQL: &'static str;
    const __GOM_INSERT_IF_ABSENT_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_CREATED_SQL: &'static str;
    const __GOM_SELECT_BY_KEY_FOR_UPDATE_SQL: &'static str;
    const __GOM_DELETE_BY_KEY_SQL: &'static str;
    const __GOM_COMPOSITE_UPDATE_PREFIX_SQL: &'static str;
    const __GOM_COMPOSITE_UPDATE_WHERE_SQL: &'static str;
    const __GOM_INSERT_COLUMNS: &'static [&'static str];
    const __GOM_INSERT_VALUES: &'static [&'static str];
    const __GOM_INSERT_IF_ABSENT_CONFLICTS: &'static [&'static str];
    const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
    const __GOM_MANAGED_VERSION_COLUMN: Option<&'static str>;
    /// Whether hook event IDs come from the stored row rather than the
    /// caller's key, because the database may store a key in another spelling.
    const __GOM_EVENT_ID_FROM_STORED_ROW: bool;

    fn __gom_entity_key(&self) -> Self::Key;

    fn __gom_key_values(key: &Self::Key) -> Vec<SqlValue>;

    fn __gom_key_from_create_input(input: &Self::CreateInput) -> Self::Key;

    fn __gom_insert_binds(input: &Self::CreateInput) -> crate::Result<Vec<SqlValue>>;

    fn __gom_validate_create_input(input: &Self::CreateInput) -> crate::Result<()>;

    fn __gom_validate_update_input(input: &Self::UpdateInput) -> crate::Result<()>;

    fn __gom_build_update_assignments(
        input: &Self::UpdateInput,
    ) -> crate::Result<(Vec<String>, Vec<&'static str>, Vec<SqlValue>)>;

    fn __gom_capture_state(&self) -> crate::Result<EntityState>;

    fn __gom_require_version_headroom(&self) -> crate::Result<()>;

    fn __gom_validate_scalar_write_filter(filter: &Self::WhereInput) -> crate::Result<()>;

    fn __gom_fetch_existing_after_conflict<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        key: &'a Self::Key,
        lookup_input: &'a Self::CreateInput,
    ) -> impl Future<Output = crate::Result<Option<Self>>> + Send + 'a;

    fn __gom_queue_change<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        entity: &'a Self,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a;

    /// [`Self::__gom_queue_change`] for a write that knows the row's
    /// before-image and, for updates, the changed SQL columns. An update that
    /// moves a propagated relation also queues the commit-witnessed
    /// invalidation of its former target, and same-table companions use
    /// `changed_columns` to skip unmapped updates. The default ignores
    /// `before` and `changed_columns`.
    fn __gom_queue_change_with_before<'a>(
        hook_ctx: &'a mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        before: Option<&'a Self>,
        entity: &'a Self,
        changed_columns: Option<&'a [&'static str]>,
    ) -> impl Future<Output = crate::Result<()>> + Send + 'a {
        let _ = (before, changed_columns);
        Self::__gom_queue_change(hook_ctx, action, entity)
    }

    /// [`GeneratedWriteConfig::__gom_note_relation_write`] for a composite-key
    /// repository write. The default records nothing.
    fn __gom_composite_note_relation_write(
        hook_ctx: &mut MutationContext<'_, Self::RepoBackend>,
        action: ChangeAction,
        before: Option<&Self>,
        after: Option<&Self>,
        changed_columns: Option<&[&'static str]>,
    ) -> crate::Result<()> {
        let _ = (hook_ctx, action, before, after, changed_columns);
        Ok(())
    }
}

/// Hook event ID of a composite-key row. SQL Server can store a temporal key in
/// another spelling than the caller's, so those events use the stored row's key.
fn composite_event_id<T>(stored: Option<&T>, key: &T::Key) -> String
where
    T: GeneratedCompositeKeyRepository,
    T::RepoBackend: WriteBackend,
{
    match stored {
        Some(row) if T::__GOM_EVENT_ID_FROM_STORED_ROW => {
            composite_key_id(&T::__gom_key_values(&row.__gom_entity_key()))
        }
        _ => composite_key_id(&T::__gom_key_values(key)),
    }
}

/// Fetch one composite-key row inside a mutation transaction with `lock_mode`.
#[doc(hidden)]
pub async fn __composite_fetch_by_key_locking<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    composite_fetch_by_key_locking::<T, B>(hook_ctx, key, lock_mode).await
}

pub(crate) async fn composite_fetch_by_key_locking<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
    lock_mode: RowLockMode,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    if hook_ctx.transaction_mode() == TransactionMode::ReadSnapshot {
        return hook_ctx
            .__gom_read_snapshot_key::<T>(&T::__gom_key_values(key))
            .await;
    }
    let sql = match lock_mode {
        RowLockMode::None => T::__GOM_SELECT_BY_KEY_SQL,
        RowLockMode::CreatedRowReadback => T::__GOM_SELECT_BY_KEY_CREATED_SQL,
        RowLockMode::ForUpdate => T::__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL,
    };
    let rows = hook_ctx.fetch_rows(sql, &T::__gom_key_values(key)).await?;
    if rows.len() > 1 {
        return Err(runtime_error(
            "complete composite key matched more than one row",
        ));
    }
    rows.first().map(T::from_row).transpose()
}

/// Read-authorized composite-key lookup inside a [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_find_by_key_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let entity =
        composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate).await?;
    if let Some(entity) = entity.as_ref()
        && !hook_ctx
            .__policy()
            .can_read_row(
                None,
                T::entity_name(),
                T::metadata().read_policy,
                EntityAccessSurface::Repository,
                entity as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?
    {
        return Ok(None);
    }
    Ok(entity)
}

/// Insert one composite-key row inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_insert_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    mut input: T::CreateInput,
) -> crate::Result<T>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<T> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
        {
            T::__gom_validate_create_input(&input)?;
            let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
            db.run_before_create_with_context(
                &mut write_ctx,
                &mut input as &mut (dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
            T::__gom_validate_create_input(&input)?;
        }
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;
        __apply_repository_create_fields::<B, T::CreateInput>(
            &db,
            T::entity_name(),
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;
        let key = T::__gom_key_from_create_input(&input);
        let event_id = composite_key_id(&T::__gom_key_values(&key));
        let bind_values = T::__gom_insert_binds(&input)?;
        let changes =
            mutation_changes_for_entity::<T>(T::__GOM_CREATE_MUTATION_FIELDS, &bind_values);
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: changes.clone(),
                    before_state: None,
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let result = hook_ctx
            .execute(T::__GOM_COMPOSITE_INSERT_SQL, &bind_values)
            .await?;
        if B::rows_affected(&result) != 1 {
            return Err(runtime_error(
                "composite-key insert did not affect exactly one row",
            ));
        }
        let entity =
            composite_fetch_by_key_locking::<T, B>(hook_ctx, &key, RowLockMode::CreatedRowReadback)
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
        T::__gom_composite_note_relation_write(
            hook_ctx,
            ChangeAction::Created,
            None,
            Some(&entity),
            None,
        )?;
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: composite_event_id::<T>(Some(&entity), &key),
                    changes,
                    before_state: None,
                    after_state: Some(entity.__gom_capture_state()?),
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

/// Insert one composite-key row if absent inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_insert_if_absent_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    mut input: T::CreateInput,
) -> crate::Result<InsertIfAbsentOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<InsertIfAbsentOutcome<T>> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
        {
            T::__gom_validate_create_input(&input)?;
            let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
            db.run_before_create_with_context(
                &mut write_ctx,
                &mut input as &mut (dyn Any + Send + Sync),
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
            T::__gom_validate_create_input(&input)?;
        }
        T::authorize_repository_create_fields(&db, &input as &(dyn Any + Send + Sync)).await?;
        __apply_repository_create_fields::<B, T::CreateInput>(
            &db,
            T::entity_name(),
            &input,
            T::__GOM_CREATE_FIELDS,
        )
        .await?;
        let key = T::__gom_key_from_create_input(&input);
        let event_id = composite_key_id(&T::__gom_key_values(&key));
        let lookup_input = input.clone();
        let bind_values = T::__gom_insert_binds(&input)?;
        let changes =
            mutation_changes_for_entity::<T>(T::__GOM_CREATE_MUTATION_FIELDS, &bind_values);
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: changes.clone(),
                    before_state: None,
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let result = hook_ctx
            .execute(T::__GOM_INSERT_IF_ABSENT_SQL, &bind_values)
            .await?;
        match B::rows_affected(&result) {
            0 => {
                let existing =
                    T::__gom_fetch_existing_after_conflict(hook_ctx, &key, &lookup_input)
                        .await?
                        .ok_or(sqlx::Error::RowNotFound)?;
                db.ensure_writable_row(
                    None,
                    T::entity_name(),
                    T::metadata().write_policy,
                    EntityAccessSurface::Repository,
                    &existing as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(sqlx_error_from_graphql)?;
                return Ok(InsertIfAbsentOutcome::AlreadyPresent(existing));
            }
            1 => {}
            _ => {
                return Err(runtime_error("insert-if-absent affected more than one row"));
            }
        }
        let entity =
            composite_fetch_by_key_locking::<T, B>(hook_ctx, &key, RowLockMode::CreatedRowReadback)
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
        T::__gom_composite_note_relation_write(
            hook_ctx,
            ChangeAction::Created,
            None,
            Some(&entity),
            None,
        )?;
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Created,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: composite_event_id::<T>(Some(&entity), &key),
                    changes,
                    before_state: None,
                    after_state: Some(entity.__gom_capture_state()?),
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change(hook_ctx, ChangeAction::Created, &entity).await?;
        Ok(InsertIfAbsentOutcome::Inserted(entity))
    }
    .await;
    tracker.finish(&result);
    result
}

/// Update one composite-key row inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_update_by_key_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
    input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    composite_update_by_key_in_context::<T, B>(hook_ctx, key, input).await
}

async fn composite_update_by_key_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
    mut input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<Option<T>> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
        T::__gom_validate_update_input(&input)?;
        let Some(current_entity) =
            composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate).await?
        else {
            return Ok(None);
        };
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
            let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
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
        let event_id = composite_event_id::<T>(Some(&current_entity), key);
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Updated,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: changes.clone(),
                    before_state: Some(before_state.clone()),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let raw_sql = format!(
            "{}{}{}",
            T::__GOM_COMPOSITE_UPDATE_PREFIX_SQL,
            set_clauses.join(", "),
            T::__GOM_COMPOSITE_UPDATE_WHERE_SQL,
        );
        let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
        values.extend(T::__gom_key_values(key));
        let result = hook_ctx.execute(&sql, &values).await?;
        match B::rows_affected(&result) {
            0 => return Ok(None),
            1 => {}
            _ => {
                return Err(runtime_error(
                    "complete composite key updated more than one row",
                ));
            }
        }
        let entity = composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate)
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
        T::__gom_composite_note_relation_write(
            hook_ctx,
            ChangeAction::Updated,
            Some(&current_entity),
            Some(&entity),
            Some(&changed_fields),
        )?;
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Updated,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: composite_event_id::<T>(Some(&entity), key),
                    changes,
                    before_state: Some(before_state),
                    after_state: Some(entity.__gom_capture_state()?),
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change_with_before(
            hook_ctx,
            ChangeAction::Updated,
            Some(&current_entity),
            &entity,
            Some(changed_fields.as_slice()),
        )
        .await?;
        Ok(Some(entity))
    }
    .await;
    tracker.finish(&result);
    result
}

/// Delete one composite-key row inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_delete_by_key_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    composite_delete_by_key_in_context::<T, B>(hook_ctx, key).await
}

async fn composite_delete_by_key_in_context<T, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<bool> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
        let Some(entity) =
            composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate).await?
        else {
            return Ok(false);
        };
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
        let event_id = composite_event_id::<T>(Some(&entity), key);
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Deleted,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id.clone(),
                    changes: Vec::new(),
                    before_state: Some(before_state.clone()),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let values = T::__gom_key_values(key);
        let image =
            private_delete_image::<T, B>(hook_ctx, T::__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL, &values)
                .await?;
        let result = hook_ctx
            .execute(T::__GOM_DELETE_BY_KEY_SQL, &values)
            .await?;
        match B::rows_affected(&result) {
            0 => return Ok(false),
            1 => {}
            _ => {
                return Err(runtime_error(
                    "complete composite key deleted more than one row",
                ));
            }
        }
        T::__gom_composite_note_relation_write(
            hook_ctx,
            ChangeAction::Deleted,
            Some(&entity),
            None,
            None,
        )?;
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Deleted,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: Vec::new(),
                    before_state: Some(before_state),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change_with_before(
            hook_ctx,
            ChangeAction::Deleted,
            image.as_ref(),
            &entity,
            None,
        )
        .await?;
        Ok(true)
    }
    .await;
    tracker.finish(&result);
    result
}

/// Bounded bulk update for a composite-key entity inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_update_where_bounded_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<BoundedMutationOutcome> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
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
        let keys: Vec<T::Key> = rows.iter().map(T::__gom_entity_key).collect();
        let mut affected = 0_u32;
        for key in keys {
            if composite_update_by_key_in_context::<T, B>(hook_ctx, &key, input.clone())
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

/// Bounded bulk delete for a composite-key entity inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_delete_where_bounded_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    where_input: T::WhereInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<BoundedMutationOutcome> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_validate_scalar_write_filter(&where_input)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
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
        let keys: Vec<T::Key> = rows.iter().map(T::__gom_entity_key).collect();
        let mut affected = 0_u32;
        for key in keys {
            if composite_delete_by_key_in_context::<T, B>(hook_ctx, &key).await? {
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

/// Conditional composite-key update inside an existing [`MutationContext`].
#[doc(hidden)]
pub async fn __composite_update_if_in_context<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    key: &T::Key,
    expected: T::WhereInput,
    mut input: T::UpdateInput,
) -> crate::Result<PredicateUpdateOutcome<T>>
where
    B: WriteBackend,
    T: GeneratedCompositeKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    let tracker = hook_ctx.__track_writes();
    let result: crate::Result<PredicateUpdateOutcome<T>> = async {
        hook_ctx
            .database()?
            .ensure_row_write_provider(T::entity_name(), T::metadata().write_policy)
            .map_err(sqlx_error_from_graphql)?;
        let db = hook_ctx.__policy();
        require_composite_repository_write_policy(&db)?;
        if expected.is_empty() {
            return Err(runtime_error(
                "conditional update requires a non-empty typed expected predicate",
            ));
        }
        if expected.requires_in_memory_filtering(B::DIALECT) {
            return Err(runtime_error(
                "conditional update predicate must be fully database-renderable",
            ));
        }
        T::__gom_validate_update_input(&input)?;
        let Some(current_entity) =
            composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate).await?
        else {
            return Ok(PredicateUpdateOutcome::NotFound);
        };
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
            let mut write_ctx = WriteInputContext::internal(T::entity_name(), hook_ctx);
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
        let expected_query = EntityQuery::<T, B>::new().filter(&expected);
        let (delete_sql, expected_values) = expected_query.try_build_delete_sql()?;
        let expected_clause = delete_sql
            .split_once(" WHERE ")
            .map(|(_, clause)| clause)
            .ok_or_else(|| runtime_error("conditional predicate rendered empty SQL"))?;
        current_entity.__gom_require_version_headroom()?;
        let before_state = current_entity.__gom_capture_state()?;
        let changes = mutation_changes_for_entity::<T>(&changed_fields, &values);
        let event_id = composite_event_id::<T>(Some(&current_entity), key);
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::Before,
                    action: ChangeAction::Updated,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: event_id,
                    changes: changes.clone(),
                    before_state: Some(before_state.clone()),
                    after_state: None,
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        let raw_sql = format!(
            "{}{}{} AND ({expected_clause})",
            T::__GOM_COMPOSITE_UPDATE_PREFIX_SQL,
            set_clauses.join(", "),
            T::__GOM_COMPOSITE_UPDATE_WHERE_SQL,
        );
        let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
        values.extend(T::__gom_key_values(key));
        values.extend(expected_values);
        let result = hook_ctx.execute(&sql, &values).await?;
        match B::rows_affected(&result) {
            0 => {
                return if composite_fetch_by_key_locking::<T, B>(
                    hook_ctx,
                    key,
                    RowLockMode::ForUpdate,
                )
                .await?
                .is_some()
                {
                    Ok(PredicateUpdateOutcome::PredicateConflict)
                } else {
                    Ok(PredicateUpdateOutcome::NotFound)
                };
            }
            1 => {}
            _ => {
                return Err(runtime_error(
                    "conditional complete-key update affected more than one row",
                ));
            }
        }
        let entity = composite_fetch_by_key_locking::<T, B>(hook_ctx, key, RowLockMode::ForUpdate)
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
        T::__gom_composite_note_relation_write(
            hook_ctx,
            ChangeAction::Updated,
            Some(&current_entity),
            Some(&entity),
            Some(&changed_fields),
        )?;
        hook_ctx
            .__run_entity_mutation_hook::<T>(
                None,
                &MutationEvent {
                    phase: MutationPhase::After,
                    action: ChangeAction::Updated,
                    entity_name: T::entity_name(),
                    table_name: T::TABLE_NAME,
                    metadata: T::metadata(),
                    id: composite_event_id::<T>(Some(&entity), key),
                    changes,
                    before_state: Some(before_state),
                    after_state: Some(entity.__gom_capture_state()?),
                },
            )
            .await
            .map_err(sqlx_error_from_graphql)?;
        T::__gom_queue_change_with_before(
            hook_ctx,
            ChangeAction::Updated,
            Some(&current_entity),
            &entity,
            Some(changed_fields.as_slice()),
        )
        .await?;
        Ok(PredicateUpdateOutcome::Updated(entity))
    }
    .await;
    tracker.finish(&result);
    result
}

/// Standalone transaction runner for `MutationContext::insert`.
#[doc(hidden)]
pub async fn __run_mutation_context_insert<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    input: T::CreateInput,
) -> crate::Result<T>
where
    B: WriteBackend,
    T: MutationContextInsert<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let entity = context.insert::<T>(input).await;
    context
        .finish_write(entity.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::insert_if_absent`.
#[doc(hidden)]
pub async fn __run_mutation_context_insert_if_absent<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    input: T::CreateInput,
) -> crate::Result<InsertIfAbsentOutcome<T>>
where
    B: WriteBackend,
    T: MutationContextInsertIfAbsent<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let outcome = context.insert_if_absent::<T>(input).await;
    context
        .finish_write(outcome.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::update_by_key`.
#[doc(hidden)]
pub async fn __run_mutation_context_update_by_key<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    key: &T::Key,
    input: T::UpdateInput,
) -> crate::Result<Option<T>>
where
    B: WriteBackend,
    T: MutationContextUpdateByKey<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let entity = context.update_by_key::<T>(key, input).await;
    context
        .finish_write(entity.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::delete_by_key`.
#[doc(hidden)]
pub async fn __run_mutation_context_delete_by_key<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    key: &T::Key,
) -> crate::Result<bool>
where
    B: WriteBackend,
    T: MutationContextDeleteByKey<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let deleted = context.delete_by_key::<T>(key).await;
    context
        .finish_write(deleted.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::update_where_bounded`.
#[doc(hidden)]
pub async fn __run_mutation_context_update_where_bounded<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    where_input: T::WhereInput,
    input: T::UpdateInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: MutationContextBoundedUpdateWhere<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let outcome = context
        .update_where_bounded::<T>(where_input, input, limit)
        .await;
    context
        .finish_write(outcome.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::delete_where_bounded`.
#[doc(hidden)]
pub async fn __run_mutation_context_delete_where_bounded<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    where_input: T::WhereInput,
    limit: MutationLimit,
) -> crate::Result<BoundedMutationOutcome>
where
    B: WriteBackend,
    T: MutationContextBoundedDeleteWhere<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::StateMachine).await?;
    let outcome = context.delete_where_bounded::<T>(where_input, limit).await;
    context
        .finish_write(outcome.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Standalone transaction runner for `MutationContext::update_if`.
#[doc(hidden)]
pub async fn __run_mutation_context_update_if<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    key: &T::Key,
    expected: T::Expected,
    input: T::UpdateInput,
) -> crate::Result<PredicateUpdateOutcome<T>>
where
    B: WriteBackend,
    T: MutationContextPredicateUpdate<B> + Entity,
{
    let mut context = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let outcome = context.update_if::<T>(key, expected, input).await;
    context
        .finish_write(outcome.map(WriteEnd::Commit), None, std::convert::identity)
        .await
}

/// Rebuild the full-text search index for every row of `T`.
#[doc(hidden)]
pub async fn __rebuild_search_index<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
) -> crate::Result<()>
where
    B: WriteBackend,
    T: Entity
        + DatabaseEntity
        + DatabaseRls
        + DatabaseSearchSchema
        + SearchableEntity
        + FromSqlRow<B>
        + Clone
        + Send
        + Sync
        + 'static,
{
    let Some(index) = <T as DatabaseSearchSchema>::search_index() else {
        return Ok(());
    };
    if !index.enabled {
        return Ok(());
    }
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let written = async {
        if B::DIALECT == DatabaseBackend::Postgres {
            hook_ctx
                .execute("SET LOCAL row_security = off", &[])
                .await?;
        }
        let rows = EntityQuery::<T, B>::new()
            .fetch_all_in_transaction(&mut hook_ctx)
            .await?;
        for entity in &rows {
            let document = <T as SearchableEntity>::search_document(entity);
            upsert_search_document_on::<B>(&mut hook_ctx, index, &document).await?;
        }
        Ok(WriteEnd::Commit(()))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
}

/// Rebuild the full-text search document for one authorized row of `T`.
#[doc(hidden)]
pub async fn __rebuild_search_document<T, B>(
    _token: GeneratedCallToken,
    db: &Database<B>,
    key_values: Vec<SqlValue>,
) -> crate::Result<()>
where
    B: WriteBackend,
    T: Entity
        + DatabaseEntity
        + DatabaseRls
        + DatabaseSearchSchema
        + SearchableEntity
        + FromSqlRow<B>
        + Clone
        + Send
        + Sync
        + 'static,
{
    let Some(index) = <T as DatabaseSearchSchema>::search_index() else {
        return Ok(());
    };
    if !index.enabled {
        return Ok(());
    }
    let where_clause =
        build_primary_key_where_clause(B::DIALECT, <T as DatabaseEntity>::PRIMARY_KEYS)?;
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
    let query = with_repository_read_visibility(
        db,
        EntityQuery::<T, B>::new().where_values(&where_clause, key_values),
    )
    .await?;
    // The short guarded read finishes before host callbacks, which may
    // query through a one-connection pool. They authorize the exact
    // fetched row used for the document; the later index write is separate.
    let entity = if B::DIALECT == DatabaseBackend::Postgres {
        let mut read_tx = B::begin_write_transaction(db.pool(), TransactionMode::Default).await?;
        B::execute_in_transaction(&mut read_tx, "SET LOCAL row_security = off", &[]).await?;
        let entity = query.fetch_one_in_write_transaction(&mut read_tx).await?;
        B::commit_write_transaction(read_tx).await?;
        entity
    } else {
        query.fetch_one(db).await?
    };
    let Some(entity) = entity else {
        return Ok(());
    };
    if !db
        .can_read_row(
            None,
            entity_name,
            T::metadata().read_policy,
            EntityAccessSurface::Repository,
            &entity as &(dyn Any + Send + Sync),
        )
        .await
        .map_err(sqlx_error_from_graphql)?
    {
        return Ok(());
    }
    for field in T::repository_field_policies() {
        db.ensure_repository_readable_field(
            None,
            entity_name,
            field.api_name,
            field.read_policy,
            Some(&entity as &(dyn Any + Send + Sync)),
        )
        .await
        .map_err(sqlx_error_from_public)?;
    }
    let document = <T as SearchableEntity>::search_document(&entity);
    let mut hook_ctx = MutationContext::<B>::begin(db, TransactionMode::Default).await?;
    let written = async {
        if B::DIALECT == DatabaseBackend::Postgres {
            hook_ctx
                .execute("SET LOCAL row_security = off", &[])
                .await?;
        }
        upsert_search_document_on::<B>(&mut hook_ctx, index, &document).await?;
        Ok(WriteEnd::Commit(()))
    }
    .await;
    hook_ctx
        .finish_write(written, None, std::convert::identity)
        .await
}

/// Maintain the entity's search document inside an active write transaction.
#[doc(hidden)]
pub async fn __maintain_search_document_on<T, B>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    action: ChangeAction,
    entity: &T,
) -> crate::Result<()>
where
    B: WriteBackend,
    T: DatabaseSearchSchema + SearchableEntity,
{
    if let Some(index) = <T as DatabaseSearchSchema>::search_index()
        && index.enabled
    {
        match action {
            ChangeAction::Deleted => {
                let key = <T as SearchableEntity>::search_key(entity);
                delete_search_document_on::<B>(hook_ctx, index, &key).await?;
            }
            ChangeAction::Created | ChangeAction::Updated => {
                let document = <T as SearchableEntity>::search_document(entity);
                upsert_search_document_on::<B>(hook_ctx, index, &document).await?;
            }
        }
    }
    Ok(())
}

/// Queue a direct changed event and optional subscription witness synchronously.
type PublishChangedReplayFn<B, E> = fn(&Database<B>, SubscriptionEvent<E, B>);

#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn __queue_direct_changed_event<B, E>(
    _token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    action: ChangeAction,
    mut event: E,
    key_values: Vec<SqlValue>,
    clear_entity: fn(&mut E),
    publish_replay: Option<PublishChangedReplayFn<B, E>>,
    commit_only: bool,
) where
    B: WriteBackend,
    E: Clone + Send + Sync + 'static,
{
    if commit_only {
        hook_ctx.queue_changed_replay(event.clone(), Database::emit_event);
    } else {
        hook_ctx.queue_event(event.clone());
    }
    if action != ChangeAction::Deleted {
        clear_entity(&mut event);
    }
    if let Some(witness) = SubscriptionEvent::<E, B>::new(
        event,
        key_values,
        action == ChangeAction::Deleted,
        Vec::new(),
    ) {
        match publish_replay {
            Some(publish) => hook_ctx.queue_changed_replay(witness, publish),
            None if commit_only => hook_ctx.queue_changed_replay(witness, Database::emit_event),
            None => hook_ctx.queue_event(witness),
        }
    }
}

// Only skip a notification when we can prove that the columns are distinct.
// A path, malformed delimiter or other uncertain spelling stays eligible.
fn companion_column_name(dialect: DatabaseBackend, column: &str) -> Option<Cow<'_, str>> {
    let mut bytes = column.bytes();
    let name = if matches!(bytes.next()?, b'a'..=b'z' | b'A'..=b'Z' | b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$'))
    {
        if dialect == DatabaseBackend::Postgres {
            Cow::Owned(super::dialect::postgres_resolved_identifier(column))
        } else {
            Cow::Borrowed(column)
        }
    } else {
        Cow::Owned(dialect.delimited_column_name(column)?)
    };
    // PostgreSQL can truncate names and SQL Server catalogue collations can
    // equate non-ASCII names beyond the ASCII case folding used below.
    match dialect {
        DatabaseBackend::Postgres if name.len() > 63 => None,
        DatabaseBackend::Mssql if !name.is_ascii() => None,
        DatabaseBackend::Mysql => None,
        _ => Some(name),
    }
}

fn companion_columns_may_match(dialect: DatabaseBackend, assigned: &str, mapped: &str) -> bool {
    if assigned == mapped {
        return true;
    }
    let (Some(assigned), Some(mapped)) = (
        companion_column_name(dialect, assigned),
        companion_column_name(dialect, mapped),
    ) else {
        return true;
    };
    match dialect {
        DatabaseBackend::Postgres => assigned == mapped,
        DatabaseBackend::Mssql => assigned
            .trim_end_matches(' ')
            .eq_ignore_ascii_case(mapped.trim_end_matches(' ')),
        _ => assigned.eq_ignore_ascii_case(&mapped),
    }
}

// The explicit columns include bound fields (and CAS's version). Chain in
// generated expressions separately so hook field/value pairs stay aligned.
// An unknown assignment set cannot safely rule out any projection.
fn companion_applies<S: __ChangedCompanionSource, P: Entity + 'static, B: WriteBackend>(
    hook_ctx: &MutationContext<'_, B>,
    action: ChangeAction,
    explicit: Option<&[&str]>,
) -> crate::Result<bool> {
    if !hook_ctx.database()?.is_changed_companion_enabled::<P>() {
        return Ok(false);
    }
    Ok(action != ChangeAction::Updated
        || explicit.is_none_or(|columns| {
            columns.iter().chain(S::AUTOMATIC_COLUMNS).any(|assigned| {
                P::columns()
                    .iter()
                    .any(|column| companion_columns_may_match(B::DIALECT, assigned, column.name))
            })
        }))
}

fn checked_projection<S, P, B>(source: &S) -> crate::Result<P>
where
    B: WriteBackend,
    S: __ChangedCompanionSource,
    P: ChangedCompanion<S, B> + __ChangedCompanionTarget<B, PrimaryKey = S::PrimaryKey>,
{
    let projected = P::project(source);
    if projected.__gom_companion_key_values() != source.__gom_companion_source_key_values() {
        return Err(runtime_error(format!(
            "ChangedCompanion<{}>::project for {} must preserve primary-key values",
            S::entity_name(),
            P::entity_name(),
        )));
    }
    Ok(projected)
}

/// Capture projected relation tuples before an After hook can supersede them.
#[doc(hidden)]
pub fn __record_companion_write<S, P, B>(
    hook_ctx: &mut MutationContext<'_, B>,
    action: ChangeAction,
    before: Option<&S>,
    after: Option<&S>,
    changed_columns: Option<&[&str]>,
) -> crate::Result<()>
where
    B: WriteBackend,
    S: __ChangedCompanionSource,
    P: ChangedCompanion<S, B> + __ChangedCompanionTarget<B, PrimaryKey = S::PrimaryKey>,
{
    if !P::HAS_RELATIONS || !companion_applies::<S, P, B>(hook_ctx, action, changed_columns)? {
        return Ok(());
    }
    let project = checked_projection::<S, P, B>;
    P::__gom_record_companion_write(
        hook_ctx,
        action,
        before.map(project).transpose()?.as_ref(),
        after.map(project).transpose()?.as_ref(),
    )
}

/// Queue a same-table companion's key-only witness and upward propagation.
#[doc(hidden)]
pub async fn __queue_companion_changed<S, P, B>(
    token: GeneratedCallToken,
    hook_ctx: &mut MutationContext<'_, B>,
    action: ChangeAction,
    before: Option<&S>,
    source: &S,
    changed_columns: Option<&[&str]>,
) -> crate::Result<()>
where
    B: WriteBackend,
    S: __ChangedCompanionSource + Send + Sync + 'static,
    P: ChangedCompanion<S, B> + __ChangedCompanionTarget<B, PrimaryKey = S::PrimaryKey>,
{
    if !companion_applies::<S, P, B>(hook_ctx, action, changed_columns)? {
        return Ok(());
    }
    queue_companion_changed_boxed::<S, P, B>(token, hook_ctx, action, before, source).await
}

fn queue_companion_changed_boxed<'a, S, P, B>(
    token: GeneratedCallToken,
    hook_ctx: &'a mut MutationContext<'_, B>,
    action: ChangeAction,
    before: Option<&'a S>,
    source: &'a S,
) -> futures::future::BoxFuture<'a, crate::Result<()>>
where
    B: WriteBackend,
    S: __ChangedCompanionSource + Send + Sync + 'static,
    P: ChangedCompanion<S, B> + __ChangedCompanionTarget<B, PrimaryKey = S::PrimaryKey>,
{
    Box::pin(async move {
        let projected = checked_projection::<S, P, B>(source)?;
        let keys = projected.__gom_companion_key_values();
        let previous = before
            .filter(|_| P::HAS_RELATIONS)
            .map(checked_projection::<S, P, B>)
            .transpose()?;
        if action != ChangeAction::Deleted {
            let event = projected.__gom_companion_direct_event(action);
            if let Some(witness) =
                SubscriptionEvent::<P::ChangedEvent, B>::new(event, keys.clone(), false, Vec::new())
            {
                match P::__gom_companion_publish_replay() {
                    Some(publish) => hook_ctx.queue_changed_replay(witness, publish),
                    None => hook_ctx.queue_companion_witness(witness),
                }
            }
        }
        if !P::HAS_RELATIONS {
            return Ok(());
        }
        let source_id = projected.__gom_companion_source_id();
        let mut visited = __origin_propagation_visited(token, P::entity_name(), &keys, &source_id)?;
        P::__gom_propagate_companion(
            hook_ctx,
            action,
            previous.as_ref(),
            &projected,
            &source_id,
            &mut visited,
        )
        .await
    })
}

/// Seed the visited dedupe set before propagating a direct changed event.
#[doc(hidden)]
pub fn __origin_propagation_visited(
    _token: GeneratedCallToken,
    entity_name: &str,
    key_values: &[SqlValue],
    source_id: &str,
) -> crate::Result<HashSet<String>> {
    let origin_target_id = composite_key_id(key_values);
    let origin_dedupe_key =
        serde_json::to_string(&(entity_name, origin_target_id, entity_name, source_id))
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
    Ok(HashSet::from([origin_dedupe_key]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_columns_follow_backend_identifier_rules() {
        use DatabaseBackend::{Mssql, Postgres, Sqlite};

        for (dialect, left, right) in [
            (Sqlite, "\"Revision\"", "revision"),
            (Sqlite, "[folder_id]", "`FOLDER_ID`"),
            (Sqlite, "`a``b`", "\"a`b\""),
            (Postgres, "\"revision\"", "revision"),
            (Postgres, "Revision", "revision"),
            (Mssql, "[folder_id]", "folder_id"),
            (Mssql, "\"FOLDER_ID\"", "folder_id"),
            (Mssql, "[a]]b]", "\"A]B\""),
            (Mssql, "\"a\"\"b\"", "[A\"B]"),
            (Mssql, "[folder_id ]", "folder_id"),
            (Mssql, "\"revision  \"", "revision"),
            (Mssql, "[a]]b ]", "\"a]b\""),
        ] {
            assert!(companion_columns_may_match(dialect, left, right));
            assert!(companion_columns_may_match(dialect, right, left));
        }
        assert!(!companion_columns_may_match(
            Postgres,
            "\"Revision\"",
            "revision"
        ));
        assert!(!companion_columns_may_match(
            Postgres,
            "\"a\"\"B\"",
            "\"a\"\"b\""
        ));
        assert!(!companion_columns_may_match(Mssql, "[a]]b]", "[ab]"));
        assert!(!companion_columns_may_match(
            Mssql,
            "[ folder_id]",
            "folder_id"
        ));
        assert!(!companion_columns_may_match(
            Sqlite,
            "\"folder_id \"",
            "folder_id"
        ));
        assert!(!companion_columns_may_match(
            Postgres,
            "\"folder_id \"",
            "folder_id"
        ));
    }

    #[test]
    fn companion_columns_skip_only_known_disjoint_assignments() {
        use DatabaseBackend::{Mssql, Postgres, Sqlite};

        for dialect in [Sqlite, Postgres, Mssql] {
            for uncertain in ["", "\"broken", "\"a\"b\"", "t.title", "a\0b"] {
                assert!(companion_columns_may_match(dialect, uncertain, "title"));
                assert!(companion_columns_may_match(dialect, "title", uncertain));
            }
            assert!(!companion_columns_may_match(
                dialect,
                "lease_heartbeat_at",
                "title"
            ));
            assert!(!companion_columns_may_match(
                dialect,
                "\"heartbeat_at\"",
                "title"
            ));
        }
        assert!(companion_columns_may_match(Sqlite, "[a]]b]", "title"));
        assert!(companion_columns_may_match(Mssql, "[broken", "title"));
        assert!(companion_columns_may_match(
            Postgres,
            &"a".repeat(64),
            "title"
        ));
    }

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
