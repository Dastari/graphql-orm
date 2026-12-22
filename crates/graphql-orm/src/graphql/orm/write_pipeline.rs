//! The authorization pipeline of generated GraphQL writes (#724, #504, #921).
//!
//! Generated create, update, upsert, delete, bulk and nested-create resolvers
//! call these functions instead of inlining the sequence. This module is the
//! one place that fixes its order:
//!
//! 1. **Request admission** ([`__admit_generated_write_request`]): resolver
//!    authentication, the PostgreSQL RLS request context, the operation's
//!    declared scopes, then the assurance declared for the operation's own
//!    root field. The authentication mode, the scope declarations and that
//!    coordinate are read from the entity's generated
//!    [`GeneratedWriteConfig`]; the caller names only the operation
//!    ([`GeneratedWriteKind`]) and passes the request's values of the scalar
//!    arguments a scope template names. The backend is the entity's own,
//!    from the same configuration, and the admitted request is typed by it.
//! 2. **Entity admission** ([`GeneratedWriteRequest::__admit_entity`] and its
//!    bulk variant): the request's `Database`, the entity write policy on the
//!    `GraphqlMutation` surface, then the row-policy provider check. It
//!    yields a [`GeneratedWriteAdmission`].
//! 3. **Target admission**: the locking read narrowed by the write-target
//!    prefilter, then the row read/write classification
//!    ([`GeneratedWriteAdmission::__lock_target`] for a single row;
//!    [`bulk_write_targets`](super::bulk_write_targets) for a bulk write), or
//!    the locked lookup of an upsert's conflict key
//!    ([`GeneratedWriteAdmission::__lookup_upsert_target`]) and then the row
//!    write decision on the row it found
//!    ([`GeneratedWriteAdmission::__admit_upsert_target`]). An admission
//!    admits a target once: the attempt is claimed before its first await. A dependent-delete
//!    root admits its target unlocked
//!    ([`GeneratedWriteAdmission::__read_target`]) and its plan admits each
//!    row again under a lock.
//! 4. **Hook dispatch** (`MutationContext::__run_generated_write_hook`,
//!    crate-private): a mutation hook's transaction presents the originating
//!    request only when invoked inside `graphql-orm` with the issued
//!    [`GeneratedWriteAuthority`] of this dispatch, and the entity write
//!    decision is asked once more before each invocation that attaches it.
//!
//! Ordinary single-row creates, nested creates, upserts, updates, deletes,
//! bulk writes, and dependent-delete roots/steps all run inside this module
//! (`standalone_create::__run_generated_create`,
//! `nested_create::__run_generated_nested_create`,
//! `graphql_upsert::__run_generated_upsert`, [`__run_generated_update`],
//! [`__run_generated_delete`], [`__run_generated_bulk_update`],
//! [`__run_generated_bulk_delete`], and `dependent_delete`). Generated code
//! never calls `MutationContext::__run_generated_write_hook` directly. Create
//! and upsert share the generated field-policy descriptors when both
//! operations are available.
//!
//! # The authority
//!
//! A [`GeneratedWriteAuthority`] has no public constructor: the only way to
//! obtain one is to run steps 1 and 2. It is **issued** only when the
//! admission its operation needs is complete: at entity admission for a
//! create, which has no target, and at target admission (step 3) for an
//! update, a delete, an upsert and a bulk write. A target that is absent or
//! refused, a bulk filter that admits no row, and the unlocked read of a
//! dependent-delete root issue nothing.
//!
//! An authority is bound to what it was earned under:
//!
//! - **one request and one invocation**: the request's query environment,
//!   the root field (by response key and by the position of its selection in
//!   the document) and one invocation of that root field. Each request
//!   admission of a root starts a new invocation, and the transaction its
//!   admission begins carries it. A nested child is admitted through its
//!   parent's admission and inherits the parent's invocation, so the
//!   synthetic child-field contexts of a nested create share it with their
//!   root, and a repeated selection of the same root field does not;
//! - **one operation**: the operation kind, the entity, and the field whose
//!   context was admitted (the root field, or a nested child's synthetic
//!   create field);
//! - **one `Database`**: the handle the entity was admitted on, by an
//!   identity the handle keeps for its lifetime (a clone is another handle),
//!   which must be the handle of the transaction that dispatches the hook;
//! - **one transaction**: the transaction target admission ran in, or for a
//!   create the transaction that carries its invocation;
//! - **the admitted rows**: the key of the row a single-row target admission
//!   locked, the branch an upsert's own lookup decided (a new row that
//!   carries the conflict key it looked up, or the key of the row it found),
//!   or the keys of the rows a bulk target admission
//!   selected. Each row dispatches one `Before` and one `After`, and a new
//!   row its `After` only after its `Before`.
//!
//! Entity admission, target admission, the bulk entry points and hook
//! dispatch **refuse** a request whose admission or authority does not match:
//! the call fails before any hook runs. Generated code always presents the
//! authority of its own admission, so a refusal means the dispatch was not
//! written by the macros.
//!
//! Everything here is macro-internal and hidden from the documentation.
//! Entry points that generated resolvers invoke are `pub` because generated
//! code compiles in the host's crate, while
//! `MutationContext::__run_generated_write_hook` is `pub(crate)` so host code
//! cannot dispatch hooks with originating-request authority outside the
//! pipeline. Host code cannot choose the authentication mode, scope
//! declarations, assurance coordinate or backend of an admission, obtain an
//! authority before admission is complete, or present one anywhere else.

use super::{
    ChangeAction, DatabaseEntity, DatabaseRls, DbAuthContext, DependentDeleteGuard, Entity,
    EntityAccessKind, EntityAccessSurface, EntityMetadata, EntityQuery, FromSqlRow,
    GraphqlOperationKind, MutationContext, MutationPhase, OrmBackend, RepositoryFieldPolicyDef,
    SqlValue, TransactionMode, WriteBackend, WriteInputContext, core::WriteEnd,
    entity_state_for_entity, mutation_changes,
};
use crate::db::Database;
use crate::graphql::auth::ResolverAuthMode;
use crate::graphql::errors::{
    MutationOutcomeTracker, OrmErrorCode, OrmPublicError, graphql_error_from_callback,
    graphql_error_from_sqlx,
};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

/// When a generated create-input field needs a write decision.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum GeneratedCreateFieldCheck {
    Never,
    WhenSupplied,
    Always,
}

impl GeneratedCreateFieldCheck {
    fn applies(self, name: &str, supplied: &HashSet<&'static str>) -> bool {
        match self {
            Self::Never => false,
            Self::WhenSupplied => supplied.contains(name),
            Self::Always => true,
        }
    }
}

/// Typed access to a field in the input shared by generated create and upsert.
#[doc(hidden)]
pub struct GeneratedCreateField<I> {
    pub name: &'static str,
    pub policy: Option<&'static str>,
    pub column: &'static str,
    pub conflict_key: bool,
    pub create_check: GeneratedCreateFieldCheck,
    pub update_check: GeneratedCreateFieldCheck,
    pub repo_create: bool,
    pub repo_upsert_create: bool,
    pub repo_upsert_update: bool,
    pub value: fn(&I) -> &(dyn Any + Send + Sync),
    pub clear: Option<fn(&mut I)>,
}

/// The resolver branch that is about to write the checked input.
#[doc(hidden)]
pub enum GeneratedCreateFieldMode<'a> {
    /// Require all original field decisions before consulting a journal.
    ReceiptLookup,
    Create {
        nested: bool,
    },
    Upsert {
        current: Option<&'a (dyn Any + Send + Sync)>,
    },
}

/// Check the fields in declaration order under the resolver's request.
///
/// An ignored denial on the update branch removes the column from both the
/// SQL assignment list and the hook's change list.
#[doc(hidden)]
pub async fn __apply_generated_create_fields<B: OrmBackend, I>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    entity: &'static str,
    input: &mut I,
    supplied: &HashSet<&'static str>,
    fields: &[GeneratedCreateField<I>],
    mode: GeneratedCreateFieldMode<'_>,
) -> async_graphql::Result<Vec<&'static str>> {
    let (current, upsert_insert, strict) = match mode {
        GeneratedCreateFieldMode::ReceiptLookup => (None, false, true),
        GeneratedCreateFieldMode::Create { nested } => (None, false, nested),
        GeneratedCreateFieldMode::Upsert { current } => (current, current.is_none(), false),
    };
    let mut denied_columns = Vec::new();
    for field in fields {
        let check = if current.is_some() {
            field.update_check
        } else {
            field.create_check
        };
        if !check.applies(field.name, supplied) {
            continue;
        }
        let value = Some((field.value)(input));
        // An upsert insert must use the same conflict key as its lookup.
        if let Some(clear) = field
            .clear
            .filter(|_| !(upsert_insert && field.conflict_key))
        {
            let allowed = db
                .check_field_write(ctx, entity, field.name, field.policy, current, value)
                .await
                .map_err(graphql_error_from_callback)?;
            if !allowed {
                if strict {
                    return Err(OrmPublicError::field_write_denied(field.name).into_graphql_error());
                }
                clear(input);
                if current.is_some() {
                    denied_columns.push(field.column);
                }
            }
        } else {
            db.ensure_writable_field(ctx, entity, field.name, field.policy, current, value)
                .await
                .map_err(graphql_error_from_callback)?;
        }
    }
    Ok(denied_columns)
}

/// Check every create field a repository insert writes, in declaration order.
#[doc(hidden)]
pub async fn __apply_repository_create_fields<B: OrmBackend, I>(
    db: &Database<B>,
    entity: &'static str,
    input: &I,
    fields: &[GeneratedCreateField<I>],
) -> crate::Result<()> {
    for field in fields {
        if !field.repo_create {
            continue;
        }
        db.ensure_repository_writable_field(
            None,
            entity,
            field.name,
            field.policy,
            None,
            Some((field.value)(input)),
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    Ok(())
}

/// Check every field a repository upsert writes, in declaration order.
#[doc(hidden)]
pub async fn __apply_repository_upsert_fields<B: OrmBackend, I>(
    db: &Database<B>,
    entity: &'static str,
    existing: Option<&(dyn Any + Send + Sync)>,
    input: &I,
    fields: &[GeneratedCreateField<I>],
) -> crate::Result<()> {
    for field in fields {
        let applies = if existing.is_some() {
            field.repo_upsert_update
        } else {
            field.repo_upsert_create
        };
        if !applies {
            continue;
        }
        db.ensure_repository_writable_field(
            None,
            entity,
            field.name,
            field.policy,
            existing,
            Some((field.value)(input)),
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    Ok(())
}

/// Typed access to a field in a generated update input.
#[doc(hidden)]
pub struct GeneratedUpdateField<I> {
    pub name: &'static str,
    pub policy: Option<&'static str>,
    pub graphql_check: GeneratedCreateFieldCheck,
    pub repo_check: bool,
    pub value: fn(&I) -> Option<&(dyn Any + Send + Sync)>,
    pub clear: fn(&mut I),
}

/// Check single-row GraphQL update fields in declaration order, clearing
/// fields whose write policy denies them.
#[doc(hidden)]
pub async fn __apply_generated_update_fields<B: OrmBackend, I>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    entity: &'static str,
    current: &(dyn Any + Send + Sync),
    input: &mut I,
    supplied: &HashSet<&'static str>,
    fields: &[GeneratedUpdateField<I>],
) -> async_graphql::Result<()> {
    for field in fields {
        if !field.graphql_check.applies(field.name, supplied) {
            continue;
        }
        let Some(value) = (field.value)(input) else {
            continue;
        };
        let allowed = db
            .check_field_write(
                ctx,
                entity,
                field.name,
                field.policy,
                Some(current),
                Some(value),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        if !allowed {
            (field.clear)(input);
        }
    }
    Ok(())
}

/// Check bulk GraphQL update fields for one target row, recording any denied
/// field in `omitted` so the operation-wide omission pass clears it everywhere.
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn __apply_bulk_update_fields<B: OrmBackend, I>(
    db: &Database<B>,
    ctx: &async_graphql::Context<'_>,
    entity: &'static str,
    current: &(dyn Any + Send + Sync),
    input: &mut I,
    supplied: &HashSet<&'static str>,
    omitted: &mut HashSet<&'static str>,
    fields: &[GeneratedUpdateField<I>],
) -> crate::Result<()> {
    for field in fields {
        if !field.graphql_check.applies(field.name, supplied) {
            continue;
        }
        let Some(value) = (field.value)(input) else {
            continue;
        };
        let allowed = db
            .check_field_write(
                ctx,
                entity,
                field.name,
                field.policy,
                Some(current),
                Some(value),
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if !allowed {
            omitted.insert(field.name);
            (field.clear)(input);
        }
    }
    Ok(())
}

/// Clear every field denied on any row during a bulk GraphQL update.
#[doc(hidden)]
pub fn __apply_bulk_update_omissions<I>(
    input: &mut I,
    omitted: &HashSet<&'static str>,
    fields: &[GeneratedUpdateField<I>],
) {
    if omitted.is_empty() {
        return;
    }
    for field in fields {
        if omitted.contains(field.name) {
            (field.clear)(input);
        }
    }
}

/// Check every supplied field a repository update writes, in declaration order.
#[doc(hidden)]
pub async fn __apply_repository_update_fields<B: OrmBackend, I>(
    db: &Database<B>,
    entity: &'static str,
    existing: Option<&(dyn Any + Send + Sync)>,
    input: &I,
    fields: &[GeneratedUpdateField<I>],
) -> crate::Result<()> {
    for field in fields {
        if !field.repo_check {
            continue;
        }
        let Some(value) = (field.value)(input) else {
            continue;
        };
        db.ensure_repository_writable_field(
            None,
            entity,
            field.name,
            field.policy,
            existing,
            Some(value),
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_public)?;
    }
    Ok(())
}

/// The text of every binding refusal.
const MISMATCH: &str =
    "generated write admission does not match this request, operation or database";

/// The refusal of a request, admission or authority that does not match the
/// call it is presented to.
fn mismatch() -> async_graphql::Error {
    async_graphql::Error::new(MISMATCH)
}

/// Result of a generated GraphQL bulk write (`updateMany` or `deleteMany`).
#[doc(hidden)]
pub enum GeneratedBulkWriteOutcome<'ctx, T, B: OrmBackend> {
    EmptyFilter(&'static str),
    Refused(async_graphql::Error),
    Committed {
        count: i64,
        rows: Vec<T>,
        db: &'ctx Database<B>,
    },
}

// Most bulk refusals belong in the payload. Contention must reach the
// field error with its typed source intact, even without outcome reporting.
fn bulk_error<'ctx, T, B: OrmBackend>(
    db: &'ctx Database<B>,
    outcome: &MutationOutcomeTracker,
    error: sqlx::Error,
) -> async_graphql::Result<GeneratedBulkWriteOutcome<'ctx, T, B>> {
    let error = graphql_error_from_sqlx(error);
    #[cfg(feature = "sqlite")]
    if crate::db::SqliteMutationContention::is_refusal(&error) {
        return Err(error);
    }
    if outcome.outcome() == crate::graphql::errors::MutationOutcome::Unknown
        && db.mutation_error_outcome_enabled()
    {
        return Err(error);
    }
    Ok(GeneratedBulkWriteOutcome::Refused(error))
}

/// Run a generated GraphQL `updateMany` mutation through commit.
#[doc(hidden)]
pub async fn __run_generated_bulk_update<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    where_input: Option<T::WhereInput>,
    input: T::UpdateInput,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedBulkWriteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: super::repository_write::GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    use super::DatabaseFilter;
    crate::graphql::input_validation::require_generated_input_validation(ctx)?;
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::UpdateMany, scope_arguments)?;
    let write = match request.__admit_entity_bulk(ctx).await? {
        Ok(admission) => admission,
        Err(error) => return Ok(GeneratedBulkWriteOutcome::Refused(error)),
    };
    let db = write.db();
    let Some(filter) = where_input.filter(|f| !f.is_empty()) else {
        return Ok(GeneratedBulkWriteOutcome::EmptyFilter(
            "Where filter is required for bulk update and must not be empty",
        ));
    };
    if let Err(error) = T::__gom_validate_scalar_write_filter(&filter) {
        return Ok(GeneratedBulkWriteOutcome::Refused(graphql_error_from_sqlx(
            error,
        )));
    }
    if let Err(error) =
        super::authorize_read_fields::<T, B>(db, ctx, DatabaseFilter::referenced_fields(&filter))
            .await
    {
        return Ok(GeneratedBulkWriteOutcome::Refused(error));
    }
    let mut rows = Vec::new();
    match super::repository_write::update_where_with_auth::<T, B>(
        db,
        filter,
        input,
        write.auth_context(),
        Some((ctx, write.authority())),
        Some(&mut rows),
        Some(outcome),
    )
    .await
    {
        Ok(count) => Ok(GeneratedBulkWriteOutcome::Committed { count, rows, db }),
        Err(error) => bulk_error(db, outcome, error),
    }
}

/// Run a generated GraphQL `deleteMany` mutation through commit.
#[doc(hidden)]
pub async fn __run_generated_bulk_delete<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    where_input: Option<T::WhereInput>,
    reject_unplanned_delete_effects: bool,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedBulkWriteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: super::repository_write::GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>,
{
    use super::DatabaseFilter;
    crate::graphql::input_validation::require_generated_input_validation(ctx)?;
    if reject_unplanned_delete_effects && ctx.data_opt::<DependentDeleteGuard>().is_some() {
        return Err(async_graphql::Error::new(
            "Dependent delete effect plan unavailable",
        ));
    }
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::DeleteMany, scope_arguments)?;
    let write = match request.__admit_entity_bulk(ctx).await? {
        Ok(admission) => admission,
        Err(error) => return Ok(GeneratedBulkWriteOutcome::Refused(error)),
    };
    let db = write.db();
    let Some(filter) = where_input.filter(|f| !f.is_empty()) else {
        return Ok(GeneratedBulkWriteOutcome::EmptyFilter(
            "Where filter is required for bulk delete and must not be empty",
        ));
    };
    if let Err(error) = T::__gom_validate_scalar_write_filter(&filter) {
        return Ok(GeneratedBulkWriteOutcome::Refused(graphql_error_from_sqlx(
            error,
        )));
    }
    if let Err(error) =
        super::authorize_read_fields::<T, B>(db, ctx, DatabaseFilter::referenced_fields(&filter))
            .await
    {
        return Ok(GeneratedBulkWriteOutcome::Refused(error));
    }
    let mut rows = Vec::new();
    match super::repository_write::delete_matching_with_auth::<T, B>(
        db,
        filter,
        write.auth_context(),
        Some((ctx, write.authority())),
        false,
        Some(&mut rows),
        Some(outcome),
    )
    .await
    {
        Ok(count) => Ok(GeneratedBulkWriteOutcome::Committed { count, rows, db }),
        Err(error) => bulk_error(db, outcome, error),
    }
}

/// [`mismatch`] on the shared bulk write path, whose errors are repository
/// errors. Clients see an internal error either way.
pub(super) fn mismatch_error() -> sqlx::Error {
    sqlx::Error::Protocol(MISMATCH.to_owned())
}

/// A generated write operation of an entity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GeneratedWriteKind {
    Create,
    Update,
    UpdateMany,
    Delete,
    DeleteMany,
    Upsert,
}

impl GeneratedWriteKind {
    /// Whether the operation writes any number of rows.
    fn is_bulk(self) -> bool {
        matches!(self, Self::UpdateMany | Self::DeleteMany)
    }

    /// The action a hook event of an admitted existing row reports.
    fn existing_row_action(self) -> Option<ChangeAction> {
        match self {
            Self::Create => None,
            Self::Update | Self::UpdateMany | Self::Upsert => Some(ChangeAction::Updated),
            Self::Delete | Self::DeleteMany => Some(ChangeAction::Deleted),
        }
    }
}

/// The scope requirement an entity declares for one generated write.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum GeneratedWriteScopes {
    /// No `operation_authorization` covers the operation.
    None,
    /// Any-of alternatives of all-of scopes.
    Fixed(&'static [&'static [&'static str]]),
    /// Any-of alternatives of all-of scope templates over the operation's
    /// scalar arguments.
    Templates(&'static [&'static [&'static str]]),
}

impl GeneratedWriteScopes {
    fn enforce(
        self,
        ctx: &async_graphql::Context<'_>,
        arguments: &[(&str, &str)],
    ) -> async_graphql::Result<()> {
        match self {
            Self::None => {}
            Self::Fixed(alternatives) => {
                crate::graphql::auth::enforce_resolver_scopes(ctx, alternatives)?;
            }
            Self::Templates(alternatives) => {
                crate::graphql::auth::enforce_resolver_scope_templates(
                    ctx,
                    alternatives,
                    arguments,
                )?;
            }
        }
        Ok(())
    }
}

/// What an entity's declaration fixes for one generated write: the root
/// field, the resolver authentication mode and the scope requirement.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct GeneratedWriteOperation {
    field_name: &'static str,
    auth_mode: Option<ResolverAuthMode>,
    scopes: GeneratedWriteScopes,
}

impl GeneratedWriteOperation {
    #[doc(hidden)]
    pub const fn __new(
        field_name: &'static str,
        auth_mode: Option<ResolverAuthMode>,
        scopes: GeneratedWriteScopes,
    ) -> Self {
        Self {
            field_name,
            auth_mode,
            scopes,
        }
    }
}

/// The generated write configuration of an entity. `GraphQLOperations`
/// implements it, once; the pipeline reads it instead of taking the backend,
/// authentication mode, scopes, coordinate or row key from its caller.
#[doc(hidden)]
pub trait GeneratedWriteConfig {
    /// The entity's backend. Admission, target admission and an upsert's
    /// lookup all run on it.
    #[doc(hidden)]
    type Backend: OrmBackend;

    /// The operation `kind` as the entity declares it. Upsert returns
    /// `None` unless the entity generates that root.
    #[doc(hidden)]
    fn __gom_write_operation(kind: GeneratedWriteKind) -> Option<GeneratedWriteOperation>;

    /// The id a hook event of this row carries.
    #[doc(hidden)]
    fn __gom_write_key(&self) -> String;

    /// Whether admission refuses every generated write of this entity on a
    /// database without an [`EntityPolicy`](super::EntityPolicy) provider. Composite-key entities
    /// with GraphQL writes set it, as their repository writes do, so the
    /// surface is never default-allow.
    #[doc(hidden)]
    const __GOM_REQUIRES_ENTITY_POLICY: bool = false;

    /// Pass the actual request to propagation, without extending its lifetime
    /// to the transaction or storing it in any deferred event. Other writes
    /// continue through the ordinary queue callback.
    #[doc(hidden)]
    fn __gom_queue_request<'a>(
        _ctx: &'a async_graphql::Context<'_>,
        _tx: &'a mut MutationContext<'_, Self::Backend>,
        _action: ChangeAction,
        _before: Option<&'a Self>,
        _entity: &'a Self,
        _columns: Option<&'a [&'static str]>,
    ) -> impl std::future::Future<Output = crate::Result<bool>> + Send + 'a
    where
        Self: Sized,
        Self::Backend: WriteBackend,
    {
        std::future::ready(Ok(false))
    }

    /// Record a generated write of this row for committed relation
    /// transitions (#255), right after the row was written and before its
    /// `After` hooks run: the created or deleted key, or each propagated
    /// relation's tuple before (`before`) and after (`after`) an update. The
    /// default records nothing; entities with propagated relations override
    /// it.
    #[doc(hidden)]
    fn __gom_note_relation_write(
        hook_ctx: &mut MutationContext<'_, Self::Backend>,
        action: ChangeAction,
        before: Option<&Self>,
        after: Option<&Self>,
        changed_columns: Option<&[&'static str]>,
    ) -> crate::Result<()>
    where
        Self: Sized,
        Self::Backend: WriteBackend,
    {
        let _ = (hook_ctx, action, before, after, changed_columns);
        Ok(())
    }
}

/// An upsert's conflict key: each key column with the value an input gives
/// it, as a hook event's changes name and carry them.
type UpsertKey = Vec<(&'static str, super::SqlValue)>;
type UpsertLookup<T> = (Option<T>, UpsertKey);

/// The locked lookup of an upsert's conflict key, on the entity's own
/// backend. `GraphQLOperations` implements it for an entity with a generated
/// upsert, once; target admission runs it instead of trusting a row its
/// caller reports.
#[doc(hidden)]
pub trait GeneratedUpsertLookup: GeneratedWriteConfig + Sized
where
    Self::Backend: WriteBackend,
{
    /// The upsert's input, which carries the conflict key.
    #[doc(hidden)]
    type Input;

    /// Lock and return the row selected in `hook_ctx`, together with the
    /// conflict key actually bound by the lookup.
    #[doc(hidden)]
    fn __gom_upsert_lookup<'a, 'tx: 'a>(
        hook_ctx: &'a mut MutationContext<'tx, Self::Backend>,
        input: &'a Self::Input,
    ) -> futures::future::BoxFuture<'a, crate::Result<UpsertLookup<Self>>>;
}

pub(crate) mod standalone_create {
    use super::*;

    /// The key and bound values for an ordinary generated create.
    #[doc(hidden)]
    pub struct GeneratedCreateInsert<K> {
        pub key: K,
        pub values: Vec<SqlValue>,
    }

    /// Formats a composite create hook ID and keeps its key values and any owned
    /// key alive for the hook dispatch.
    #[doc(hidden)]
    pub fn __generated_create_composite_hook_id<K>(
        key: K,
        key_values: impl FnOnce(&K) -> Vec<SqlValue>,
    ) -> (String, (Vec<SqlValue>, K)) {
        let values = key_values(&key);
        (
            crate::graphql::orm::composite_key_id(&values),
            (values, key),
        )
    }

    /// Entity-specific input, insert, and readback for an ordinary generated create.
    #[doc(hidden)]
    pub trait GeneratedCreate<B: WriteBackend> {
        type Row: GeneratedWriteConfig<Backend = B>;
        type Input: Send + Sync + 'static;
        type Key: Send + Sync + 'static;

        /// `create_acknowledge = true`: the `Before` hook may acknowledge the
        /// create without writing, naming an existing row's key (#1618).
        const __GOM_CREATE_ACKNOWLEDGE: bool = false;

        /// Whether inserts omit the primary key and read back SQL Server `SCOPE_IDENTITY()`.
        const __GOM_MSSQL_IDENTITY: bool = false;

        /// Compile-time `INSERT` template emitted by `graphql-orm-macros`.
        ///
        /// Remains an associated `&'static str` constant rather than a runtime
        /// parameter because `INSERT` value lists include backend-specific
        /// macro-synthesized column expressions (spatial constructors, temporal
        /// casts, and default expressions); it is never caller-supplied at
        /// runtime.
        const __GOM_INSERT_SQL: &'static str;
        const __GOM_CREATE_MUTATION_FIELDS: &'static [&'static str];
        const __GOM_CREATE_FIELDS: &'static [GeneratedCreateField<Self::Input>];

        fn __gom_create_client_supplied(
            input: &Self::Input,
        ) -> async_graphql::Result<HashSet<&'static str>>;

        fn __gom_build_create_insert(
            input: &Self::Input,
        ) -> async_graphql::Result<GeneratedCreateInsert<Self::Key>>;

        fn __gom_identity_key_from_i64(_value: i64) -> crate::Result<Self::Key> {
            Err(sqlx::Error::Protocol(
                "SQL Server IDENTITY primary key conversion is not enabled for this entity"
                    .to_string(),
            ))
        }

        // The state owns any temporaries that the inline ID expression kept
        // alive across the hook await, including the cloned composite row key.
        fn __gom_create_input_key_id(key: &Self::Key) -> (String, impl Send);

        fn __gom_created_row_key_id(row: &Self::Row) -> (String, impl Send);

        fn __gom_read_created_row<'a>(
            tx: &'a mut MutationContext<'_, B>,
            key: &'a Self::Key,
        ) -> impl Future<Output = crate::Result<Option<Self::Row>>> + Send + 'a;

        fn __gom_queue_create_event<'a>(
            row: &'a Self::Row,
            tx: &'a mut MutationContext<'_, B>,
        ) -> impl Future<Output = crate::Result<()>> + Send + 'a;
    }

    /// Keeps the create's resolver-scoped values alive through output authorization
    /// and notification. Private fields seal the admission used to dispatch hooks.
    #[doc(hidden)]
    pub struct GeneratedCreateState<'ctx, T: GeneratedCreate<B>, B: WriteBackend> {
        // Rust drops fields in declaration order. Match the reverse order of
        // the local bindings in the resolver that performed the write inline.
        _changes: Vec<crate::graphql::orm::MutationFieldValue>,
        _values: Vec<SqlValue>,
        _sql: &'static str,
        _key: T::Key,
        _client_supplied: HashSet<&'static str>,
        _input: T::Input,
        _admission: GeneratedWriteAdmission<'ctx, B>,
        replayed: bool,
    }

    impl<T: GeneratedCreate<B>, B: WriteBackend> GeneratedCreateState<'_, T, B> {
        /// Whether the `Before` hook acknowledged this create without writing.
        /// The returned row then came from the database by the acknowledged
        /// key and must be released only through
        /// `Database::__release_graphql_replayed_mutation_output`.
        #[doc(hidden)]
        pub fn __replayed(&self) -> bool {
            self.replayed
        }
    }

    struct AdmittedCreate<'ctx, T: GeneratedCreate<B>, B: WriteBackend> {
        write: GeneratedWriteAdmission<'ctx, B>,
        input: T::Input,
        client_supplied: HashSet<&'static str>,
    }

    async fn admit_create<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
    ) -> async_graphql::Result<AdmittedCreate<'ctx, T, B>>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Row: DatabaseRls + Entity + 'static,
    {
        crate::graphql::input_validation::require_generated_input_validation(ctx)?;
        let request = __admit_generated_write_request::<T::Row>(
            ctx,
            GeneratedWriteKind::Create,
            scope_arguments,
        )?;
        let write = request.__admit_entity(ctx).await?;
        let input = make_input();
        let client_supplied = T::__gom_create_client_supplied(&input)?;
        Ok(AdmittedCreate {
            write,
            input,
            client_supplied,
        })
    }

    /// Run an ordinary generated create through commit. The resolver releases
    /// the committed row for GraphQL output and calls its notification afterward.
    /// Keep the returned state in scope during both.
    #[doc(hidden)]
    pub async fn __run_generated_create<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(GeneratedCreateState<'ctx, T, B>, T::Row, &'ctx Database<B>)>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
    {
        run_generated_create_inner(
            ctx,
            admit_create::<T, B>(ctx, scope_arguments, make_input).await?,
            None,
            None::<fn(&mut MutationContext<'_, B>) -> async_graphql::Result<()>>,
            outcome,
        )
        .await
    }

    /// [`__run_generated_create`] with a request-scoped transient input
    /// attached to the write transaction before `WriteInputTransform` and hooks
    /// run.
    #[doc(hidden)]
    pub async fn __run_generated_create_with_transient<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(GeneratedCreateState<'ctx, T, B>, T::Row, &'ctx Database<B>)>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
    {
        run_generated_create_inner(
            ctx,
            admit_create::<T, B>(ctx, scope_arguments, make_input).await?,
            None,
            Some(attach_transient),
            outcome,
        )
        .await
    }

    #[cfg(feature = "sqlite")]
    use crate::graphql::orm::SqliteBackend;

    #[cfg(feature = "sqlite")]
    async fn prepare_transaction<'ctx, T, I, S>(
        ctx: &async_graphql::Context<'ctx>,
        admitted: &AdmittedCreate<'ctx, T, SqliteBackend>,
        transient: &I,
        prepare: impl for<'a> FnOnce(
            &'a async_graphql::Context<'ctx>,
            &'a T::Input,
            &'a I,
        )
            -> futures::future::BoxFuture<'a, async_graphql::Result<S>>
        + Send,
    ) -> async_graphql::Result<MutationContext<'ctx, SqliteBackend>>
    where
        T: GeneratedCreate<SqliteBackend>,
        I: Send + Sync,
        S: Send + Sync + 'static,
    {
        let preparation = prepare(ctx, &admitted.input, transient)
            .await
            .map_err(|_| OrmPublicError::forbidden().into_graphql_error())?;
        let write = &admitted.write;
        write
            .begin_with(MutationContext::begin_prepared_create(
                write.db(),
                write.sqlite_no_wait,
                Box::new(preparation),
            ))
            .await
    }

    /// Run the typed preparation after admission and move its result into
    /// this invocation's SQLite lease before submitting BEGIN IMMEDIATE.
    #[cfg(feature = "sqlite")]
    #[doc(hidden)]
    pub async fn __run_generated_prepared_create<'ctx, T, I, S>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        transient: I,
        prepare: impl for<'a> FnOnce(
            &'a async_graphql::Context<'ctx>,
            &'a T::Input,
            &'a I,
        )
            -> futures::future::BoxFuture<'a, async_graphql::Result<S>>
        + Send,
        attach: impl FnOnce(&mut MutationContext<'_, SqliteBackend>, I) -> async_graphql::Result<()>
        + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        GeneratedCreateState<'ctx, T, SqliteBackend>,
        T::Row,
        &'ctx Database<SqliteBackend>,
    )>
    where
        T: GeneratedCreate<SqliteBackend>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        I: Send + Sync,
        S: Send + Sync + 'static,
    {
        let admitted = admit_create::<T, SqliteBackend>(ctx, scope_arguments, make_input).await?;
        let tx = prepare_transaction(ctx, &admitted, &transient, prepare).await?;
        run_generated_create_inner(
            ctx,
            admitted,
            Some(tx),
            Some(move |tx: &mut MutationContext<'_, SqliteBackend>| attach(tx, transient)),
            outcome,
        )
        .await
    }

    /// Run the typed preparation after admission and move its result into
    /// this invocation's SQLite lease before submitting BEGIN IMMEDIATE.
    #[cfg(feature = "sqlite")]
    #[doc(hidden)]
    pub async fn __run_generated_prepared_receipt_create<'ctx, T, R, I, S>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        transient: I,
        prepare: impl for<'a> FnOnce(
            &'a async_graphql::Context<'ctx>,
            &'a T::Input,
            &'a I,
        )
            -> futures::future::BoxFuture<'a, async_graphql::Result<S>>
        + Send,
        attach: impl FnOnce(&mut MutationContext<'_, SqliteBackend>, I) -> async_graphql::Result<()>
        + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(R, Option<T::Row>, &'ctx Database<SqliteBackend>)>
    where
        T: GeneratedCreate<SqliteBackend>,
        T::Input: Clone,
        R: CreateReceipt<T::Row, T::Input, SqliteBackend>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        I: Send + Sync,
        S: Send + Sync + 'static,
    {
        let admitted = admit_create::<T, SqliteBackend>(ctx, scope_arguments, make_input).await?;
        let tx = prepare_transaction(ctx, &admitted, &transient, prepare).await?;
        run_receipt_create(ctx, admitted, tx, move |tx| attach(tx, transient), outcome).await
    }

    async fn run_generated_create_inner<'ctx, T, B, F>(
        ctx: &async_graphql::Context<'ctx>,
        admitted: AdmittedCreate<'ctx, T, B>,
        mut tx: Option<MutationContext<'ctx, B>>,
        attach_transient: Option<F>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(GeneratedCreateState<'ctx, T, B>, T::Row, &'ctx Database<B>)>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        F: FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    {
        let mut admitted = admitted;
        let created = execute_create(ctx, &mut admitted, &mut tx, attach_transient, outcome).await;
        let AdmittedCreate {
            write,
            input,
            client_supplied,
        } = admitted;
        let db = write.db();
        let Some(tx) = tx else {
            return Err(created.err().unwrap_or_else(mismatch));
        };
        let (row, changes, values, sql, key, replayed) = tx
            .finish_write(
                created.map(WriteEnd::Commit),
                Some(outcome),
                graphql_error_from_sqlx,
            )
            .await?;
        let state = GeneratedCreateState {
            _changes: changes,
            _values: values,
            _sql: sql,
            _key: key,
            _client_supplied: client_supplied,
            _input: input,
            _admission: write,
            replayed,
        };
        Ok((state, row, db))
    }

    use crate::graphql::orm::CreateReceipt;
    #[cfg(feature = "_mssql")]
    use crate::graphql::orm::MssqlBackend;

    /// The same transform, field checks, INSERT, hooks and event queue for
    /// both result contracts. The caller owns transaction completion.
    async fn execute_create<'ctx, T, B, F>(
        ctx: &async_graphql::Context<'ctx>,
        admitted: &mut AdmittedCreate<'ctx, T, B>,
        tx: &mut Option<MutationContext<'ctx, B>>,
        attach_transient: Option<F>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        T::Row,
        Vec<crate::graphql::orm::MutationFieldValue>,
        Vec<SqlValue>,
        &'static str,
        T::Key,
        bool,
    )>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        F: FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    {
        let AdmittedCreate {
            write,
            input,
            client_supplied,
        } = admitted;
        let db = write.db();
        let entity = GeneratedWriteEntity::of::<T::Row>();
        // An acknowledgeable create decides on state its hook reads, like an
        // upsert, so it serializes against concurrent writers.
        let mode = if T::__GOM_CREATE_ACKNOWLEDGE {
            TransactionMode::StateMachine
        } else {
            TransactionMode::Default
        };
        if let Some(attach_transient) = attach_transient {
            let tx = match tx {
                Some(tx) => tx,
                None => tx.insert(write.begin(mode).await?),
            };
            attach_transient(tx)?;
            let mut write_ctx =
                WriteInputContext::graphql_in_transaction(ctx, entity.entity_name(), tx);
            db.run_before_create_with_context(&mut write_ctx, input)
                .await
                .map_err(graphql_error_from_callback)?;
        } else {
            db.run_before_create(Some(ctx), entity.entity_name(), input)
                .await
                .map_err(graphql_error_from_callback)?;
        }
        let sql = T::__GOM_INSERT_SQL;
        __apply_generated_create_fields::<B, T::Input>(
            db,
            ctx,
            entity.entity_name(),
            input,
            client_supplied,
            T::__GOM_CREATE_FIELDS,
            GeneratedCreateFieldMode::Create { nested: false },
        )
        .await?;
        let GeneratedCreateInsert { key, values } = T::__gom_build_create_insert(input)?;
        let changes = mutation_changes(T::__GOM_CREATE_MUTATION_FIELDS, &values);

        // A create has no pre-existing target to admit or lock. Its authority is
        // tied to this admission and the transaction it starts.
        let tx = match tx {
            Some(tx) => tx,
            None => tx.insert(write.begin(mode).await?),
        };
        let authority = Some((ctx, write.authority()));
        let action = ChangeAction::Created;
        let replay_key = {
            let (id, _key_state) = if T::__GOM_MSSQL_IDENTITY {
                (String::new(), None)
            } else {
                let (id, state) = T::__gom_create_input_key_id(&key);
                (id, Some(state))
            };
            let acknowledgement =
                T::__GOM_CREATE_ACKNOWLEDGE.then(|| tx.__arm_create_acknowledgement::<T::Row>());
            let before_hook = tx
                .__run_generated_write_hook(
                    &entity,
                    authority,
                    MutationPhase::Before,
                    action,
                    id,
                    changes.clone(),
                    None,
                    None,
                )
                .await
                .map_err(graphql_error_from_callback);
            let replay_key = match acknowledgement {
                Some(scope) => tx
                    .__finish_create_acknowledgement::<T::Key>(scope)
                    .map_err(OrmPublicError::into_graphql_error),
                None => Ok(None),
            };
            before_hook?;
            replay_key?
        };
        if let Some(replay_key) = replay_key {
            // An acknowledged replay: no INSERT, post-image check, `After`
            // hook or `Changed` event. The named row must exist now, in
            // this transaction; the resolver re-reads it from the
            // database under the read policy after the commit.
            let row = T::__gom_read_created_row(tx, &replay_key)
                .await
                .map_err(graphql_error_from_sqlx)?
                .ok_or_else(|| {
                    OrmPublicError::with_message(
                        OrmErrorCode::Conflict,
                        "the acknowledged create names no existing row",
                    )
                    .into_graphql_error()
                })?;
            return Ok((row, changes, values, sql, replay_key, true));
        }

        outcome.write_attempted();
        let key = if T::__GOM_MSSQL_IDENTITY {
            let raw_identity = tx
                .__insert_mssql_identity(sql, &values)
                .await
                .map_err(graphql_error_from_sqlx)?;
            T::__gom_identity_key_from_i64(raw_identity).map_err(graphql_error_from_sqlx)?
        } else {
            tx.execute(sql, &values)
                .await
                .map_err(graphql_error_from_sqlx)?;
            key
        };

        let row = T::__gom_read_created_row(tx, &key)
            .await
            .map_err(graphql_error_from_sqlx)?
            .ok_or_else(|| async_graphql::Error::new("Entity not found after creation"))?;
        tx.__ensure_written_row(
            Some(ctx),
            entity.entity_name(),
            entity.write_policy(),
            EntityAccessSurface::GraphqlMutation,
            &row,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        <T::Row as GeneratedWriteConfig>::__gom_note_relation_write(
            tx,
            ChangeAction::Created,
            None,
            Some(&row),
            None,
        )
        .map_err(graphql_error_from_sqlx)?;
        let after = entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?;
        {
            let (id, _key_state) = T::__gom_created_row_key_id(&row);
            tx.__run_generated_write_hook(
                &entity,
                authority,
                MutationPhase::After,
                action,
                id,
                changes.clone(),
                None,
                Some(after),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        }

        if !T::Row::__gom_queue_request(ctx, tx, ChangeAction::Created, None, &row, None)
            .await
            .map_err(graphql_error_from_sqlx)?
        {
            T::__gom_queue_create_event(&row, tx)
                .await
                .map_err(graphql_error_from_sqlx)?;
        }
        Ok((row, changes, values, sql, key, false))
    }

    /// Host-owned external journal. No target access on a replay or refusal.
    #[cfg(feature = "_mssql")]
    #[doc(hidden)]
    pub async fn __run_generated_external_receipt_create<'ctx, T, R, I>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        transient: Option<I>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(R, Option<T::Row>, &'ctx Database<MssqlBackend>)>
    where
        T: GeneratedCreate<MssqlBackend>,
        T::Input: Clone,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        I: Send + Sync + 'static,
        R: crate::graphql::orm::ExternalCreateReceipt<T::Row, T::Input, I>,
    {
        use crate::graphql::orm::{ExternalClaim, ExternalCreateDecision};
        let mut admitted =
            admit_create::<T, MssqlBackend>(ctx, scope_arguments, make_input).await?;
        let db = admitted.write.db();
        __apply_generated_create_fields(
            db,
            ctx,
            GeneratedWriteEntity::of::<T::Row>().entity_name(),
            &mut admitted.input,
            &admitted.client_supplied,
            T::__GOM_CREATE_FIELDS,
            GeneratedCreateFieldMode::ReceiptLookup,
        )
        .await?;
        let original = admitted.input.clone();
        let refuse = |_| OrmPublicError::forbidden().into_graphql_error();
        let decision = R::admit(ctx, &original, transient.as_ref())
            .await
            .map_err(refuse)?;
        let (receipt, row) = match decision {
            ExternalCreateDecision::Replay(receipt) => (receipt, None),
            ExternalCreateDecision::Claimed(claim) => {
                let state = ExternalClaim::new(claim, R::completed);
                let mut tx = admitted.write.begin(TransactionMode::Default).await?;
                let attached = state.clone().attach::<R, T::Input, I, T::Row>(&mut tx);
                let Ok(receipt) = attached.await else {
                    crate::db::log_failed_rollback(tx.rollback().await);
                    return Err(OrmPublicError::forbidden().into_graphql_error());
                };
                let mut tx = Some(tx);
                let result = execute_create(
                    ctx,
                    &mut admitted,
                    &mut tx,
                    Some(move |tx: &mut MutationContext<'_, MssqlBackend>| {
                        if let Some(value) = transient {
                            tx.__set_transient_input(value)?;
                        }
                        Ok(())
                    }),
                    outcome,
                )
                .await;
                let tx = tx.ok_or_else(mismatch)?;
                let row = match result {
                    Ok((row, _, _, _, _, false)) => row,
                    other => {
                        crate::db::log_failed_rollback(tx.rollback().await);
                        return Err(other.err().unwrap_or_else(mismatch));
                    }
                };
                if R::before_commit(state.value()).await.is_err() {
                    crate::db::log_failed_rollback(tx.rollback().await);
                    return Err(OrmPublicError::forbidden().into_graphql_error());
                }
                drop(state);
                tx.commit_and_emit_tracked(Some(outcome))
                    .await
                    .map_err(graphql_error_from_sqlx)?;
                let receipt = receipt
                    .await
                    .map_err(|_| OrmPublicError::forbidden().into_graphql_error())?;
                (receipt, Some(row))
            }
        };
        receipt
            .authorize_read(ctx, &original)
            .await
            .map_err(refuse)?;
        Ok((receipt, row, db))
    }

    /// Begin the journal lookup under writer serialization, including for
    /// creates without a transient argument.
    #[doc(hidden)]
    pub async fn __run_generated_receipt_create<'ctx, T, B, R>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> T::Input + Send,
        attach: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(R, Option<T::Row>, &'ctx Database<B>)>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Input: Clone,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        R: CreateReceipt<T::Row, T::Input, B>,
    {
        let admitted = admit_create::<T, B>(ctx, scope_arguments, make_input).await?;
        let tx = admitted.write.begin(TransactionMode::StateMachine).await?;
        run_receipt_create(ctx, admitted, tx, attach, outcome).await
    }

    async fn run_receipt_create<'ctx, T, B, R>(
        ctx: &async_graphql::Context<'ctx>,
        mut admitted: AdmittedCreate<'ctx, T, B>,
        transaction: MutationContext<'ctx, B>,
        attach: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(R, Option<T::Row>, &'ctx Database<B>)>
    where
        B: WriteBackend,
        T: GeneratedCreate<B>,
        T::Input: Clone,
        T::Row: DatabaseRls + Entity + serde::Serialize + Clone + Send + Sync + 'static,
        R: CreateReceipt<T::Row, T::Input, B>,
    {
        let db = admitted.write.db();
        let original = admitted.input.clone();
        let mut tx = Some(transaction);
        let refuse = |_| OrmPublicError::forbidden().into_graphql_error();
        let result = async {
            let journal = tx.as_mut().ok_or_else(mismatch)?;
            attach(journal)?;
            // Never let an ignored denial turn a different request into a
            // journal match. Recheck transformed values on the write branch.
            __apply_generated_create_fields(
                db,
                ctx,
                GeneratedWriteEntity::of::<T::Row>().entity_name(),
                &mut admitted.input,
                &admitted.client_supplied,
                T::__GOM_CREATE_FIELDS,
                GeneratedCreateFieldMode::ReceiptLookup,
            )
            .await?;
            if let Some(receipt) = R::lookup(ctx, journal, &original).await.map_err(refuse)? {
                if journal.write_refused() || journal.runtime_cannot_commit() {
                    return Err(mismatch());
                }
                return Ok((receipt, None));
            }
            let (row, _changes, _values, _sql, _key, acknowledged) = execute_create(
                ctx,
                &mut admitted,
                &mut tx,
                Some(|_: &mut MutationContext<'_, B>| Ok(())),
                outcome,
            )
            .await?;
            if acknowledged {
                return Err(mismatch());
            }
            let receipt = R::record(ctx, tx.as_mut().ok_or_else(mismatch)?, &original, &row)
                .await
                .map_err(refuse)?;
            Ok((receipt, Some(row)))
        }
        .await;
        let tx = tx.ok_or_else(mismatch)?;
        let (receipt, row) = match result {
            Ok((receipt, None)) => {
                // Even a rollback failure must withhold the receipt. Never
                // commit lookup work, events or deferred actions.
                tx.rollback().await.map_err(graphql_error_from_sqlx)?;
                (receipt, None)
            }
            other => {
                tx.finish_write(
                    other.map(WriteEnd::Commit),
                    Some(outcome),
                    graphql_error_from_sqlx,
                )
                .await?
            }
        };
        receipt
            .authorize_read(ctx, &original)
            .await
            .map_err(refuse)?;
        Ok((receipt, row, db))
    }
}

pub(crate) mod nested_create {
    use super::*;
    use crate::graphql::orm::repository_write::{
        GeneratedSingleKeyRepository, RowLockMode, fetch_by_bound_id,
    };

    const MAX_NESTED_CREATE_CHILDREN: usize = 50;

    /// Compare two MSSQL temporal string spellings at their declared SQL Server
    /// physical type inside the active write transaction.
    #[cfg(feature = "_mssql")]
    #[doc(hidden)]
    pub async fn __mssql_temporal_identity_mismatch<B: WriteBackend>(
        tx: &mut MutationContext<'_, B>,
        sql_type: &str,
        stored: &str,
        expected: &str,
    ) -> async_graphql::Result<bool> {
        let sql = if sql_type.starts_with("DATETIMEOFFSET") {
            "SELECT 1 AS matched WHERE @P1 = @P2 AND DATEPART(TZOFFSET, @P1) = DATEPART(TZOFFSET, @P2)"
        } else {
            "SELECT 1 AS matched WHERE @P1 = @P2"
        };
        Ok(tx
            .fetch_rows(
                sql,
                &[
                    SqlValue::String(stored.to_owned()).with_mssql_write_type(sql_type),
                    SqlValue::String(expected.to_owned()).with_mssql_write_type(sql_type),
                ],
            )
            .await
            .map_err(graphql_error_from_sqlx)?
            .is_empty())
    }

    /// Entity-specific hooks for a child entity participating in a generated
    /// GraphQL nested create (`nested_create_keys`).
    #[doc(hidden)]
    pub trait GeneratedNestedCreateChild<B: WriteBackend>:
        GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>
    {
        type NestedInput: Send + Sync;
        type Binding: Clone + Send + Sync;

        const __GOM_CREATE_MUTATION_NAME: &'static str;
        const __GOM_INPUT_ARG_NAME: &'static str;

        fn __gom_nested_context_bindings(
            values: &mut async_graphql::indexmap::IndexMap<
                async_graphql::Name,
                async_graphql::Value,
            >,
            binding: &Self::Binding,
        );

        fn __gom_nested_into_create_input(
            input: Self::NestedInput,
            binding: &Self::Binding,
        ) -> Self::CreateInput;

        fn __gom_nested_supplied_key(input: &Self::CreateInput) -> Option<String>;

        fn __gom_nested_client_supplied(
            input: &Self::CreateInput,
        ) -> async_graphql::Result<HashSet<&'static str>>;

        fn __gom_nested_temporal_binding<'a>(
            _db: &'a Database<B>,
            binding: Self::Binding,
            _parent_types: &'a [Option<&'static str>],
        ) -> impl Future<Output = async_graphql::Result<Self::Binding>> + Send + 'a {
            async move { Ok(binding) }
        }

        fn __gom_nested_input_matches_binding(
            input: &Self::CreateInput,
            binding: &Self::Binding,
        ) -> bool;

        fn __gom_nested_row_matches_binding<'a>(
            hook_ctx: &'a mut MutationContext<'_, B>,
            row: &'a Self,
            binding: &'a Self::Binding,
        ) -> impl Future<Output = async_graphql::Result<bool>> + Send + 'a;

        fn __gom_nested_create_input_key_id(key: &Self::Id) -> (String, impl Send);

        fn __gom_nested_created_row_key_id(row: &Self) -> (String, impl Send);
    }

    struct PreparedNestedCreateChild<C: GeneratedNestedCreateChild<B>, B: WriteBackend> {
        supplied_key: Option<String>,
        prepared_key: String,
        key: C::Id,
        values: Vec<SqlValue>,
        binding: C::Binding,
        field: async_graphql::Positioned<async_graphql::parser::types::Field>,
        authority: GeneratedWriteAuthority,
    }

    /// Opaque prepared child rows for one relation of a nested create, plus the
    /// parent binding they were prepared against. Private fields seal the child
    /// write authorities.
    #[doc(hidden)]
    pub struct PreparedNestedCreateGroup<C: GeneratedNestedCreateChild<B>, B: WriteBackend> {
        binding: C::Binding,
        rows: Vec<PreparedNestedCreateChild<C, B>>,
    }

    /// Opaque prepare context handed to a nested-create parent's child
    /// preparation callback. Keeps the parent's write admission private so
    /// authority cannot escape, while tracking duplicate child keys across all
    /// relations.
    #[doc(hidden)]
    pub struct NestedCreatePrepareContext<'p, 'ctx, B: OrmBackend> {
        admission: &'p GeneratedWriteAdmission<'ctx, B>,
        nested_values: async_graphql::indexmap::IndexMap<async_graphql::Name, async_graphql::Value>,
        supplied_keys: HashSet<(&'static str, String)>,
        child_keys: HashSet<(&'static str, String)>,
    }

    impl<'p, 'ctx, B: WriteBackend> NestedCreatePrepareContext<'p, 'ctx, B> {
        fn new(
            ctx: &async_graphql::Context<'_>,
            admission: &'p GeneratedWriteAdmission<'ctx, B>,
            input_arg_name: &str,
            nested: bool,
            child_count: usize,
        ) -> async_graphql::Result<Self> {
            let nested_values = if nested {
                let async_graphql::Value::Object(values) =
                    crate::graphql::input_validation::__nested_create_arguments(
                        ctx,
                        input_arg_name,
                    )?
                else {
                    return Err(
                        OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error()
                    );
                };
                values
            } else {
                Default::default()
            };
            Ok(Self {
                admission,
                nested_values,
                supplied_keys: HashSet::with_capacity(child_count),
                child_keys: HashSet::with_capacity(child_count),
            })
        }

        /// Admit, transform, check bindings and field policies, and detect
        /// duplicate primary keys for one child relation list.
        #[doc(hidden)]
        pub async fn prepare_children<C>(
            &mut self,
            ctx: &async_graphql::Context<'_>,
            relation_graphql_name: &str,
            children: Vec<C::NestedInput>,
            binding: C::Binding,
            parent_types: &[Option<&'static str>],
        ) -> async_graphql::Result<PreparedNestedCreateGroup<C, B>>
        where
            C: GeneratedNestedCreateChild<B>,
        {
            let values = crate::graphql::input_validation::__nested_create_list(
                self.nested_values.shift_remove(relation_graphql_name),
            );
            if values.len() != children.len() {
                return Err(OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error());
            }
            let binding = if children.is_empty() || !parent_types.iter().any(Option::is_some) {
                binding
            } else {
                C::__gom_nested_temporal_binding(self.admission.db(), binding, parent_types).await?
            };
            let mut rows = Vec::with_capacity(children.len());
            for (child, value) in children.into_iter().zip(values) {
                let prepared = prepare_nested_create_child::<C, B>(
                    ctx,
                    self.admission,
                    child,
                    value,
                    &binding,
                )
                .await?;
                let table = <C as DatabaseEntity>::TABLE_NAME;
                if prepared
                    .supplied_key
                    .as_deref()
                    .is_some_and(|key| !self.supplied_keys.insert((table, key.to_owned())))
                    || !self
                        .child_keys
                        .insert((table, prepared.prepared_key.clone()))
                {
                    return Err(OrmPublicError::with_message(
                        OrmErrorCode::InvalidInput,
                        "duplicate child primary key in nested create",
                    )
                    .into_graphql_error());
                }
                rows.push(prepared);
            }
            Ok(PreparedNestedCreateGroup { binding, rows })
        }
    }

    /// Opaque write context handed to a nested-create parent's child write
    /// callback. Private fields seal the transaction and outcome tracker.
    #[doc(hidden)]
    pub struct NestedCreateWriteContext<'tx, 'ctx, B: WriteBackend> {
        hook_ctx: &'tx mut MutationContext<'ctx, B>,
        outcome: &'tx MutationOutcomeTracker,
    }

    #[cfg(feature = "_mssql")]
    impl<B: WriteBackend> NestedCreateWriteContext<'_, '_, B> {
        #[doc(hidden)]
        pub async fn __mssql_temporal_identity_mismatch(
            &mut self,
            sql_type: &str,
            stored: &str,
            expected: &str,
        ) -> async_graphql::Result<bool> {
            __mssql_temporal_identity_mismatch(self.hook_ctx, sql_type, stored, expected).await
        }
    }

    impl<C: GeneratedNestedCreateChild<B>, B: WriteBackend> PreparedNestedCreateGroup<C, B> {
        /// Whether this prepared group has no child rows to write.
        #[doc(hidden)]
        pub fn is_empty(&self) -> bool {
            self.rows.is_empty()
        }

        /// The parent key binding these child rows were prepared against.
        #[doc(hidden)]
        pub fn binding(&self) -> &C::Binding {
            &self.binding
        }

        /// Verify the persisted parent still matches the prepared binding, then
        /// write every prepared child row in list order inside the shared
        /// transaction.
        #[doc(hidden)]
        pub async fn write(
            self,
            ctx: &async_graphql::Context<'_>,
            tx: &mut NestedCreateWriteContext<'_, '_, B>,
            parent_matches: bool,
        ) -> async_graphql::Result<()> {
            if !self.rows.is_empty() && !parent_matches {
                return Err(OrmPublicError::forbidden().into_graphql_error());
            }
            for row in self.rows {
                write_nested_create_child::<C, B>(ctx, tx.hook_ctx, tx.outcome, row).await?;
            }
            Ok(())
        }
    }

    async fn prepare_nested_create_child<C, B>(
        ctx: &async_graphql::Context<'_>,
        parent: &GeneratedWriteAdmission<'_, B>,
        child: C::NestedInput,
        values: async_graphql::Value,
        binding: &C::Binding,
    ) -> async_graphql::Result<PreparedNestedCreateChild<C, B>>
    where
        B: WriteBackend,
        C: GeneratedNestedCreateChild<B>,
    {
        let async_graphql::Value::Object(mut values) = values else {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error());
        };
        C::__gom_nested_context_bindings(&mut values, binding);
        let field = crate::graphql::input_validation::__nested_create_field(
            ctx,
            C::__GOM_CREATE_MUTATION_NAME,
            C::__GOM_INPUT_ARG_NAME,
            async_graphql::Value::Object(values),
        );
        let child_ctx = &ctx.with_field(&field);
        let entity = GeneratedWriteEntity::of::<C>();
        let request = __admit_generated_nested_create_request::<C>(child_ctx, parent)?;
        let authority = request.__admit_entity(child_ctx).await?.into_authority();
        // A child row is written in its parent's transaction, so it must be
        // served by the parent's own handle: never another root set's.
        if authority.database != parent.authority().database {
            return Err(mismatch());
        }
        let db = parent.db();
        let mut input = C::__gom_nested_into_create_input(child, binding);
        let supplied_key = C::__gom_nested_supplied_key(&input);
        let client_supplied = C::__gom_nested_client_supplied(&input)?;
        db.run_before_create(Some(child_ctx), entity.entity_name(), &mut input)
            .await
            .map_err(graphql_error_from_callback)?;
        if !C::__gom_nested_input_matches_binding(&input, binding) {
            return Err(OrmPublicError::forbidden().into_graphql_error());
        }
        __apply_generated_create_fields(
            db,
            child_ctx,
            entity.entity_name(),
            &mut input,
            &client_supplied,
            C::__GOM_CREATE_FIELDS,
            GeneratedCreateFieldMode::Create { nested: true },
        )
        .await?;
        let (key, values) = C::__gom_prepare_insert(&input).map_err(graphql_error_from_sqlx)?;
        let prepared_key = C::__gom_id_string(&key);
        Ok(PreparedNestedCreateChild {
            supplied_key,
            prepared_key,
            key,
            values,
            binding: binding.clone(),
            field,
            authority,
        })
    }

    async fn write_nested_create_child<C, B>(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_, B>,
        outcome: &MutationOutcomeTracker,
        row: PreparedNestedCreateChild<C, B>,
    ) -> async_graphql::Result<()>
    where
        B: WriteBackend,
        C: GeneratedNestedCreateChild<B>,
    {
        let PreparedNestedCreateChild {
            key,
            values,
            binding,
            field,
            authority,
            ..
        } = row;
        let child_ctx = &ctx.with_field(&field);
        let entity = GeneratedWriteEntity::of::<C>();
        let sql = C::__GOM_INSERT_SQL;
        let changes = mutation_changes(C::__GOM_CREATE_MUTATION_FIELDS, &values);
        let request = Some((child_ctx, &authority));
        let action = ChangeAction::Created;

        {
            let (id, _key_state) = C::__gom_nested_create_input_key_id(&key);
            tx.__run_generated_write_hook(
                &entity,
                request,
                MutationPhase::Before,
                action,
                id,
                changes.clone(),
                None,
                None,
            )
            .await
            .map_err(graphql_error_from_callback)?;
        }

        outcome.write_attempted();
        tx.execute(sql, &values)
            .await
            .map_err(graphql_error_from_sqlx)?;

        let created =
            fetch_by_bound_id::<C, B>(tx, C::__gom_bind_id(&key), RowLockMode::CreatedRowReadback)
                .await
                .map_err(graphql_error_from_sqlx)?
                .ok_or_else(|| async_graphql::Error::new("Entity not found after creation"))?;
        if !C::__gom_nested_row_matches_binding(tx, &created, &binding).await? {
            return Err(OrmPublicError::forbidden().into_graphql_error());
        }
        tx.__ensure_written_row(
            Some(child_ctx),
            entity.entity_name(),
            entity.write_policy(),
            EntityAccessSurface::GraphqlMutation,
            &created,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        <C as GeneratedWriteConfig>::__gom_note_relation_write(
            tx,
            ChangeAction::Created,
            None,
            Some(&created),
            None,
        )
        .map_err(graphql_error_from_sqlx)?;
        let after = created
            .__gom_capture_state()
            .map_err(graphql_error_from_sqlx)?;

        {
            let (id, _key_state) = C::__gom_nested_created_row_key_id(&created);
            tx.__run_generated_write_hook(
                &entity,
                request,
                MutationPhase::After,
                action,
                id,
                changes,
                None,
                Some(after),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        }

        if !C::__gom_queue_request(ctx, tx, action, None, &created, None)
            .await
            .map_err(graphql_error_from_sqlx)?
        {
            C::__gom_queue_change(tx, action, &created)
                .await
                .map_err(graphql_error_from_sqlx)?;
        }
        Ok(())
    }

    /// Entity-specific hooks for a parent entity with generated GraphQL
    /// `nested_create` relations.
    #[doc(hidden)]
    pub trait GeneratedNestedCreateParent<B: WriteBackend> {
        type Row: GeneratedSingleKeyRepository<RepoBackend = B> + FromSqlRow<B>;
        type GraphqlInput: Send + Sync;
        type ExtractedChildren: Send;
        type PreparedChildren: Send;

        const __GOM_INPUT_ARG_NAME: &'static str;
        const __GOM_TRANSIENT_ARGUMENT: Option<&'static str> = None;

        fn __gom_extract_nested_children(
            input: Self::GraphqlInput,
        ) -> (
            <Self::Row as GeneratedSingleKeyRepository>::CreateInput,
            Self::ExtractedChildren,
            usize,
        );

        fn __gom_create_client_supplied(
            input: &<Self::Row as GeneratedSingleKeyRepository>::CreateInput,
        ) -> async_graphql::Result<HashSet<&'static str>>;

        fn __gom_create_input_key_id(
            key: &<Self::Row as GeneratedSingleKeyRepository>::Id,
        ) -> (String, impl Send);

        fn __gom_created_row_key_id(row: &Self::Row) -> (String, impl Send);

        fn __gom_prepare_children<'a, 'p, 'ctx>(
            ctx: &'a async_graphql::Context<'ctx>,
            prepare: &'a mut NestedCreatePrepareContext<'p, 'ctx, B>,
            input: &'a <Self::Row as GeneratedSingleKeyRepository>::CreateInput,
            key: &'a <Self::Row as GeneratedSingleKeyRepository>::Id,
            children: Self::ExtractedChildren,
        ) -> impl Future<Output = async_graphql::Result<Self::PreparedChildren>> + Send + 'a;

        fn __gom_write_children<'a, 'tx, 'ctx>(
            ctx: &'a async_graphql::Context<'_>,
            tx: &'a mut NestedCreateWriteContext<'tx, 'ctx, B>,
            parent: &'a Self::Row,
            prepared: Self::PreparedChildren,
        ) -> impl Future<Output = async_graphql::Result<()>> + Send + 'a;
    }

    /// Keeps the nested create's resolver-scoped values alive through output
    /// authorization. Private fields seal the admission used to dispatch hooks.
    #[doc(hidden)]
    pub struct GeneratedNestedCreateState<'ctx, T: GeneratedNestedCreateParent<B>, B: WriteBackend> {
        // Rust drops fields in declaration order. Match the reverse order of
        // the local bindings in the resolver that performed the write inline.
        _changes: Vec<crate::graphql::orm::MutationFieldValue>,
        _values: Vec<SqlValue>,
        _sql: &'static str,
        _key: <T::Row as GeneratedSingleKeyRepository>::Id,
        _client_supplied: HashSet<&'static str>,
        _input: <T::Row as GeneratedSingleKeyRepository>::CreateInput,
        _admission: GeneratedWriteAdmission<'ctx, B>,
    }

    /// Run a generated GraphQL nested create through commit. The resolver
    /// releases the committed parent row for GraphQL output while keeping the
    /// returned state in scope.
    #[doc(hidden)]
    pub async fn __run_generated_nested_create<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        input: T::GraphqlInput,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        GeneratedNestedCreateState<'ctx, T, B>,
        T::Row,
        &'ctx Database<B>,
    )>
    where
        B: WriteBackend,
        T: GeneratedNestedCreateParent<B>,
    {
        run_generated_nested_create_inner::<T, B, _>(
            ctx,
            scope_arguments,
            input,
            None::<fn(&mut MutationContext<'_, B>) -> async_graphql::Result<()>>,
            outcome,
        )
        .await
    }

    /// [`__run_generated_nested_create`] with a request-scoped transient input
    /// attached to the write transaction before parent `WriteInputTransform`
    /// and hooks run.
    #[doc(hidden)]
    pub async fn __run_generated_nested_create_with_transient<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        input: T::GraphqlInput,
        attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        GeneratedNestedCreateState<'ctx, T, B>,
        T::Row,
        &'ctx Database<B>,
    )>
    where
        B: WriteBackend,
        T: GeneratedNestedCreateParent<B>,
    {
        run_generated_nested_create_inner::<T, B, _>(
            ctx,
            scope_arguments,
            input,
            Some(attach_transient),
            outcome,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn write_nested_parent_and_children<T, B>(
        ctx: &async_graphql::Context<'_>,
        write: &GeneratedWriteAdmission<'_, B>,
        entity: &GeneratedWriteEntity,
        tx: &mut MutationContext<'_, B>,
        outcome: &MutationOutcomeTracker,
        sql: &str,
        key: &<T::Row as GeneratedSingleKeyRepository>::Id,
        values: &[SqlValue],
        changes: &[crate::graphql::orm::MutationFieldValue],
        prepared_children: T::PreparedChildren,
    ) -> async_graphql::Result<T::Row>
    where
        B: WriteBackend,
        T: GeneratedNestedCreateParent<B>,
    {
        let authority = Some((ctx, write.authority()));
        let action = ChangeAction::Created;

        {
            let (id, _key_state) = T::__gom_create_input_key_id(key);
            tx.__run_generated_write_hook(
                entity,
                authority,
                MutationPhase::Before,
                action,
                id,
                changes.to_vec(),
                None,
                None,
            )
            .await
            .map_err(graphql_error_from_callback)?;
        }

        outcome.write_attempted();
        tx.execute(sql, values)
            .await
            .map_err(graphql_error_from_sqlx)?;

        let row = fetch_by_bound_id::<T::Row, B>(
            tx,
            T::Row::__gom_bind_id(key),
            RowLockMode::CreatedRowReadback,
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        .ok_or_else(|| async_graphql::Error::new("Entity not found after creation"))?;
        tx.__ensure_written_row(
            Some(ctx),
            entity.entity_name(),
            entity.write_policy(),
            EntityAccessSurface::GraphqlMutation,
            &row,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        <T::Row as GeneratedWriteConfig>::__gom_note_relation_write(
            tx,
            ChangeAction::Created,
            None,
            Some(&row),
            None,
        )
        .map_err(graphql_error_from_sqlx)?;
        let after = row.__gom_capture_state().map_err(graphql_error_from_sqlx)?;

        {
            let (id, _key_state) = T::__gom_created_row_key_id(&row);
            tx.__run_generated_write_hook(
                entity,
                authority,
                MutationPhase::After,
                action,
                id,
                changes.to_vec(),
                None,
                Some(after),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        }

        if !T::Row::__gom_queue_request(ctx, tx, action, None, &row, None)
            .await
            .map_err(graphql_error_from_sqlx)?
        {
            T::Row::__gom_queue_change(tx, action, &row)
                .await
                .map_err(graphql_error_from_sqlx)?;
        }

        let mut write_ctx = NestedCreateWriteContext {
            hook_ctx: tx,
            outcome,
        };
        T::__gom_write_children(ctx, &mut write_ctx, &row, prepared_children).await?;
        Ok(row)
    }

    async fn run_generated_nested_create_inner<'ctx, T, B, F>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        graphql_input: T::GraphqlInput,
        attach_transient: Option<F>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        GeneratedNestedCreateState<'ctx, T, B>,
        T::Row,
        &'ctx Database<B>,
    )>
    where
        B: WriteBackend,
        T: GeneratedNestedCreateParent<B>,
        F: FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    {
        crate::graphql::input_validation::require_generated_input_validation(ctx)?;
        if let Some(argument) = T::__GOM_TRANSIENT_ARGUMENT {
            crate::graphql::orm::__refuse_transient_variable_defaults(ctx, argument)?;
        }
        let entity = GeneratedWriteEntity::of::<T::Row>();
        let request = __admit_generated_write_request::<T::Row>(
            ctx,
            GeneratedWriteKind::Create,
            scope_arguments,
        )?;
        let write = request.__admit_entity(ctx).await?;
        let db = write.db();
        let (mut input, extracted_children, child_count) =
            T::__gom_extract_nested_children(graphql_input);
        if child_count > MAX_NESTED_CREATE_CHILDREN {
            return Err(OrmPublicError::with_message(
                OrmErrorCode::InvalidInput,
                "nested create supports at most 50 child rows",
            )
            .into_graphql_error());
        }
        let nested = child_count != 0;

        let (tx, row, changes, values, sql, key, client_supplied) = if let Some(attach_transient) =
            attach_transient
        {
            let mut tx = write.begin(TransactionMode::Default).await?;
            if let Err(error) = attach_transient(&mut tx) {
                crate::db::log_failed_rollback(tx.rollback().await);
                return Err(error);
            }
            if nested {
                tx.__hold_events_until_commit();
            }
            let write_result = async {
                let client_supplied = T::__gom_create_client_supplied(&input)?;
                {
                    let mut write_ctx = WriteInputContext::graphql_in_transaction(
                        ctx,
                        entity.entity_name(),
                        &mut tx,
                    );
                    db.run_before_create_with_context(&mut write_ctx, &mut input)
                        .await
                        .map_err(graphql_error_from_callback)?;
                }
                let sql = T::Row::__GOM_INSERT_SQL;
                __apply_generated_create_fields(
                    db,
                    ctx,
                    entity.entity_name(),
                    &mut input,
                    &client_supplied,
                    T::Row::__GOM_CREATE_FIELDS,
                    GeneratedCreateFieldMode::Create { nested },
                )
                .await?;
                let (key, values) =
                    T::Row::__gom_prepare_insert(&input).map_err(graphql_error_from_sqlx)?;
                let mut prepare = NestedCreatePrepareContext::new(
                    ctx,
                    &write,
                    T::__GOM_INPUT_ARG_NAME,
                    nested,
                    child_count,
                )?;
                let prepared_children =
                    T::__gom_prepare_children(ctx, &mut prepare, &input, &key, extracted_children)
                        .await?;
                let changes = mutation_changes(T::Row::__GOM_CREATE_MUTATION_FIELDS, &values);
                let row = write_nested_parent_and_children::<T, B>(
                    ctx,
                    &write,
                    &entity,
                    &mut tx,
                    outcome,
                    sql,
                    &key,
                    &values,
                    &changes,
                    prepared_children,
                )
                .await?;
                Ok::<_, async_graphql::Error>((row, changes, values, sql, key, client_supplied))
            }
            .await;
            match write_result {
                Ok((row, changes, values, sql, key, client_supplied)) => {
                    (tx, row, changes, values, sql, key, client_supplied)
                }
                Err(error) => {
                    crate::db::log_failed_rollback(tx.rollback().await);
                    return Err(error);
                }
            }
        } else {
            let client_supplied = T::__gom_create_client_supplied(&input)?;
            db.run_before_create(Some(ctx), entity.entity_name(), &mut input)
                .await
                .map_err(graphql_error_from_callback)?;
            let sql = T::Row::__GOM_INSERT_SQL;
            __apply_generated_create_fields(
                db,
                ctx,
                entity.entity_name(),
                &mut input,
                &client_supplied,
                T::Row::__GOM_CREATE_FIELDS,
                GeneratedCreateFieldMode::Create { nested },
            )
            .await?;
            let (key, values) =
                T::Row::__gom_prepare_insert(&input).map_err(graphql_error_from_sqlx)?;
            let mut prepare = NestedCreatePrepareContext::new(
                ctx,
                &write,
                T::__GOM_INPUT_ARG_NAME,
                nested,
                child_count,
            )?;
            let prepared_children =
                T::__gom_prepare_children(ctx, &mut prepare, &input, &key, extracted_children)
                    .await?;
            let changes = mutation_changes(T::Row::__GOM_CREATE_MUTATION_FIELDS, &values);
            let mut tx = write.begin(TransactionMode::Default).await?;
            if nested {
                tx.__hold_events_until_commit();
            }
            let write_result = write_nested_parent_and_children::<T, B>(
                ctx,
                &write,
                &entity,
                &mut tx,
                outcome,
                sql,
                &key,
                &values,
                &changes,
                prepared_children,
            )
            .await;
            match write_result {
                Ok(row) => (tx, row, changes, values, sql, key, client_supplied),
                Err(error) => {
                    crate::db::log_failed_rollback(tx.rollback().await);
                    return Err(error);
                }
            }
        };

        tx.commit_and_emit_tracked(Some(outcome))
            .await
            .map_err(graphql_error_from_sqlx)?;
        let state = GeneratedNestedCreateState {
            _changes: changes,
            _values: values,
            _sql: sql,
            _key: key,
            _client_supplied: client_supplied,
            _input: input,
            _admission: write,
        };
        Ok((state, row, db))
    }
}

pub(crate) mod graphql_upsert {
    use super::*;
    use crate::graphql::orm::repository_write::{GeneratedUpsertRepository, fetch_by_upsert};

    /// Entity-specific hooks for a generated GraphQL `upsert` resolver.
    #[doc(hidden)]
    pub trait GeneratedUpsert<B: WriteBackend> {
        type Row: GeneratedUpsertRepository<RepoBackend = B>
            + GeneratedUpsertLookup<
                Backend = B,
                Input = <Self::Row as GeneratedUpsertRepository>::CreateInput,
            > + FromSqlRow<B>;
        type BoundKeys: Send + Sync;

        const __GOM_UPSERT_ACKNOWLEDGE: bool = false;
        const __GOM_HAS_BOUND_KEYS: bool = false;
        const __GOM_TRANSIENT_ARGUMENT: Option<&'static str> = None;

        fn __gom_upsert_client_supplied(
            input: &<Self::Row as GeneratedUpsertRepository>::CreateInput,
        ) -> async_graphql::Result<HashSet<&'static str>>;

        fn __gom_resolve_principal_keys(
            ctx: &async_graphql::Context<'_>,
        ) -> async_graphql::Result<Self::BoundKeys>;

        fn __gom_assign_principal_keys(
            _keys: &Self::BoundKeys,
            _input: &mut <Self::Row as GeneratedUpsertRepository>::CreateInput,
        ) -> async_graphql::Result<()> {
            Ok(())
        }

        fn __gom_matches_principal_keys<'a>(
            _hook_ctx: &'a mut MutationContext<'_, B>,
            _keys: &'a Self::BoundKeys,
            _row: &'a Self::Row,
        ) -> impl Future<Output = async_graphql::Result<bool>> + Send + 'a {
            async move { Ok(true) }
        }

        fn __gom_matches_created_event_id<'a>(
            _hook_ctx: &'a mut MutationContext<'_, B>,
            written_id: &'a str,
            created_event_id: &'a str,
        ) -> impl Future<Output = async_graphql::Result<bool>> + Send + 'a {
            async move { Ok(written_id == created_event_id) }
        }
    }

    /// Keeps the upsert's resolver-scoped values alive through notification
    /// and output authorization. Private fields seal the admission used to
    /// dispatch hooks.
    #[doc(hidden)]
    pub struct GeneratedUpsertState<'ctx, T: GeneratedUpsert<B>, B: WriteBackend> {
        // Rust drops fields in declaration order. Match the reverse order of
        // the local bindings in the resolver that performed the write inline.
        _changes: Vec<crate::graphql::orm::MutationFieldValue>,
        _values: Vec<SqlValue>,
        _sql: std::borrow::Cow<'static, str>,
        _current: Option<T::Row>,
        _client_supplied: HashSet<&'static str>,
        _input: <T::Row as GeneratedUpsertRepository>::CreateInput,
        _bound_keys: T::BoundKeys,
        _admission: GeneratedWriteAdmission<'ctx, B>,
    }

    /// Outcome of a generated GraphQL `upsert` through commit.
    #[doc(hidden)]
    pub enum GeneratedUpsertOutcome<'ctx, T, B: OrmBackend> {
        /// An acknowledging `Before` hook accepted the locked existing row
        /// without executing DML, `After` hooks, `Changed` events, or
        /// post-commit notifications.
        Unchanged { row: T, db: &'ctx Database<B> },
        /// The upsert inserted or updated a row and committed.
        Written {
            action: ChangeAction,
            row: T,
            db: &'ctx Database<B>,
        },
    }

    /// Run a generated GraphQL `upsert` mutation through commit. The resolver
    /// handles its entity-specific notifications (for `Written`) and GraphQL
    /// output release (for both `Unchanged` and `Written`) while keeping the
    /// returned state in scope.
    #[doc(hidden)]
    pub async fn __run_generated_upsert<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        make_input: impl FnOnce() -> <T::Row as GeneratedUpsertRepository>::CreateInput + Send,
        store_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<(
        GeneratedUpsertState<'ctx, T, B>,
        GeneratedUpsertOutcome<'ctx, T::Row, B>,
    )>
    where
        B: WriteBackend,
        T: GeneratedUpsert<B>,
    {
        crate::graphql::input_validation::require_generated_input_validation(ctx)?;
        if let Some(argument) = T::__GOM_TRANSIENT_ARGUMENT {
            crate::graphql::orm::__refuse_transient_variable_defaults(ctx, argument)?;
        }
        let entity = GeneratedWriteEntity::of::<T::Row>();
        let request = __admit_generated_write_request::<T::Row>(
            ctx,
            GeneratedWriteKind::Upsert,
            scope_arguments,
        )?;
        // A principal-bound key is resolved from the verified request before
        // the entity policy, the transaction and any read or write; a failed
        // binding refuses the mutation.
        let bound_keys = T::__gom_resolve_principal_keys(ctx)?;
        let write = request.__admit_entity(ctx).await?;
        let db = write.db();
        let mut input = make_input();
        T::__gom_assign_principal_keys(&bound_keys, &mut input)?;
        let client_supplied = T::__gom_upsert_client_supplied(&input)?;
        let mut hook_ctx = write.begin(TransactionMode::StateMachine).await?;
        let upserted = async {
            let authority = Some((ctx, write.authority()));
            store_transient(&mut hook_ctx)?;
            {
                let mut write_ctx = WriteInputContext::graphql_in_transaction(
                    ctx,
                    entity.entity_name(),
                    &mut hook_ctx,
                );
                db.run_before_upsert_with_context(
                    &mut write_ctx,
                    &mut input as &mut (dyn Any + Send + Sync),
                )
                .await
                .map_err(graphql_error_from_callback)?;
            }
            // The input transform cannot replace a principal-bound key.
            T::__gom_assign_principal_keys(&bound_keys, &mut input)?;
            T::Row::__gom_upsert_validate_input(&input).map_err(graphql_error_from_sqlx)?;

            // Target admission. The runtime looks the conflict key up itself,
            // locked, in this transaction.
            let current_entity = write
                .__lookup_upsert_target::<T::Row>(ctx, &mut hook_ctx, &input)
                .await?;
            // Before any policy callback, hook or statement.
            if T::__GOM_HAS_BOUND_KEYS
                && let Some(current) = current_entity.as_ref()
                && !T::__gom_matches_principal_keys(&mut hook_ctx, &bound_keys, current).await?
            {
                return Err(hook_ctx.__refuse_principal_key_mismatch(outcome));
            }
            // The row write decision on the row the key found, if any.
            write.__admit_upsert_target::<T::Row>(ctx).await?;
            let denied_columns = __apply_generated_create_fields(
                db,
                ctx,
                entity.entity_name(),
                &mut input,
                &client_supplied,
                T::Row::__GOM_CREATE_FIELDS,
                GeneratedCreateFieldMode::Upsert {
                    current: current_entity.as_ref().map(|row| row as _),
                },
            )
            .await?;

            let action = if current_entity.is_some() {
                ChangeAction::Updated
            } else {
                ChangeAction::Created
            };
            let before_state = current_entity
                .as_ref()
                .map(T::Row::__gom_upsert_capture_state)
                .transpose()
                .map_err(graphql_error_from_sqlx)?;
            let sql = if denied_columns.is_empty() {
                std::borrow::Cow::Borrowed(T::Row::__GOM_UPSERT_SQL)
            } else {
                let update_columns: Vec<&'static str> = T::Row::__GOM_UPSERT_CHANGE_FIELDS
                    .iter()
                    .zip(T::Row::__GOM_UPSERT_UPDATE_COLUMNS.iter())
                    .filter(|(column, _)| !denied_columns.contains(column))
                    .map(|(_, rendered)| *rendered)
                    .collect();
                std::borrow::Cow::Owned(crate::graphql::orm::query::render_numbered_upsert_sql(
                    B::DIALECT,
                    T::Row::TABLE_NAME,
                    T::Row::__GOM_UPSERT_INSERT_COLUMNS,
                    T::Row::__GOM_UPSERT_INSERT_VALUES,
                    T::Row::__GOM_UPSERT_CONFLICT_COLUMNS,
                    T::Row::__GOM_UPSERT_BOUND_COLUMNS,
                    &update_columns,
                    T::Row::__gom_upsert_clock(),
                    T::Row::__GOM_UPSERT_MANAGED_VERSION_COLUMN,
                ))
            };
            let (created_pk_id, bind_values) =
                T::Row::__gom_prepare_upsert(&input).map_err(graphql_error_from_sqlx)?;
            let event_id = current_entity
                .as_ref()
                .map(T::Row::__gom_upsert_entity_id)
                .unwrap_or(created_pk_id);
            let created_event_id =
                (T::__GOM_HAS_BOUND_KEYS && current_entity.is_none()).then(|| event_id.clone());
            let changes = if action == ChangeAction::Updated {
                let change_binds = T::Row::__gom_upsert_update_change_binds(&input)
                    .map_err(graphql_error_from_sqlx)?;
                let mut changes =
                    mutation_changes(T::Row::__GOM_UPSERT_CHANGE_FIELDS, &change_binds);
                changes.retain(|change| !denied_columns.contains(&change.field.as_str()));
                changes
            } else {
                mutation_changes(T::Row::__GOM_CREATE_MUTATION_FIELDS, &bind_values)
            };

            let acknowledgement = (T::__GOM_UPSERT_ACKNOWLEDGE && current_entity.is_some())
                .then(|| hook_ctx.__arm_write_acknowledgement());
            let before_hook = hook_ctx
                .__run_generated_write_hook(
                    &entity,
                    authority,
                    MutationPhase::Before,
                    action,
                    event_id,
                    changes.clone(),
                    before_state.clone(),
                    None,
                )
                .await
                .map_err(graphql_error_from_callback);
            let acknowledged = match acknowledgement {
                Some(scope) => hook_ctx.__finish_write_acknowledgement(scope),
                None => false,
            };
            before_hook?;
            if let (true, Some(existing)) = (acknowledged, current_entity.as_ref()) {
                let existing = existing.clone();
                let state = GeneratedUpsertState {
                    _changes: changes,
                    _values: bind_values,
                    _sql: sql,
                    _current: current_entity,
                    _client_supplied: client_supplied,
                    _input: input,
                    _bound_keys: bound_keys,
                    _admission: write,
                };
                return Ok((
                    state,
                    GeneratedUpsertOutcome::Unchanged { row: existing, db },
                ));
            }

            if let Some(current) = current_entity.as_ref() {
                current
                    .__gom_upsert_require_version_headroom()
                    .map_err(graphql_error_from_sqlx)?;
            }
            outcome.write_attempted();
            hook_ctx
                .execute(&sql, &bind_values)
                .await
                .map_err(graphql_error_from_sqlx)?;
            let row = fetch_by_upsert::<T::Row, B>(&mut hook_ctx, &input)
                .await
                .map_err(graphql_error_from_sqlx)?
                .ok_or_else(|| {
                    if T::__GOM_HAS_BOUND_KEYS {
                        hook_ctx.__refuse_principal_key_mismatch(outcome)
                    } else {
                        async_graphql::Error::new("Entity not found after upsert")
                    }
                })?;
            if T::__GOM_HAS_BOUND_KEYS {
                let written_id = row.__gom_upsert_entity_id();
                let id_mismatch = match created_event_id.as_deref() {
                    Some(expected) => {
                        !T::__gom_matches_created_event_id(&mut hook_ctx, &written_id, expected)
                            .await?
                    }
                    None => false,
                };
                if !T::__gom_matches_principal_keys(&mut hook_ctx, &bound_keys, &row).await?
                    || id_mismatch
                {
                    return Err(hook_ctx.__refuse_principal_key_mismatch(outcome));
                }
            }
            hook_ctx
                .__ensure_written_row(
                    Some(ctx),
                    entity.entity_name(),
                    entity.write_policy(),
                    EntityAccessSurface::GraphqlMutation,
                    &row as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(graphql_error_from_callback)?;
            T::Row::__gom_upsert_require_version_advanced(current_entity.as_ref(), &row)
                .map_err(graphql_error_from_sqlx)?;
            // Match the SQL renderer's policy omissions, without changing hook
            // bindings. If no assignment remains, the renderer may self-assign
            // a conflict column. Treat that fallback as unknown.
            let explicit = T::Row::__GOM_UPSERT_EXPLICIT_COLUMNS;
            let filtered;
            let assigned_fields = if denied_columns.is_empty() {
                Some(explicit)
            } else if explicit.len() == T::Row::__GOM_UPSERT_CHANGE_FIELDS.len() {
                filtered = explicit
                    .iter()
                    .copied()
                    .zip(T::Row::__GOM_UPSERT_CHANGE_FIELDS)
                    .filter(|(_, field)| !denied_columns.contains(field))
                    .map(|(column, _)| column)
                    .collect::<Vec<_>>();
                (!filtered.is_empty()
                    || T::Row::__gom_upsert_clock().is_some()
                    || T::Row::__GOM_UPSERT_MANAGED_VERSION_COLUMN.is_some())
                .then_some(filtered.as_slice())
            } else {
                None
            };
            <T::Row as GeneratedWriteConfig>::__gom_note_relation_write(
                &mut hook_ctx,
                action,
                current_entity.as_ref(),
                Some(&row),
                assigned_fields,
            )
            .map_err(graphql_error_from_sqlx)?;
            let after_state = Some(
                row.__gom_upsert_capture_state()
                    .map_err(graphql_error_from_sqlx)?,
            );
            hook_ctx
                .__run_generated_write_hook(
                    &entity,
                    authority,
                    MutationPhase::After,
                    action,
                    row.__gom_upsert_entity_id(),
                    changes.clone(),
                    before_state,
                    after_state,
                )
                .await
                .map_err(graphql_error_from_callback)?;
            if !T::Row::__gom_queue_request(
                ctx,
                &mut hook_ctx,
                action,
                current_entity.as_ref(),
                &row,
                assigned_fields,
            )
            .await
            .map_err(graphql_error_from_sqlx)?
            {
                T::Row::__gom_upsert_queue_change_with_before(
                    &mut hook_ctx,
                    action,
                    current_entity.as_ref(),
                    &row,
                    assigned_fields,
                )
                .await
                .map_err(graphql_error_from_sqlx)?;
            }
            let state = GeneratedUpsertState {
                _changes: changes,
                _values: bind_values,
                _sql: sql,
                _current: current_entity,
                _client_supplied: client_supplied,
                _input: input,
                _bound_keys: bound_keys,
                _admission: write,
            };
            Ok((state, GeneratedUpsertOutcome::Written { action, row, db }))
        }
        .await;
        hook_ctx
            .finish_write(
                upserted.map(WriteEnd::Commit),
                Some(outcome),
                graphql_error_from_sqlx,
            )
            .await
    }
}

/// Entity-specific parts of an ordinary single-row generated delete.
#[doc(hidden)]
pub trait GeneratedDelete: super::repository_write::GeneratedSingleKeyRepository + Sized
where
    Self::RepoBackend: WriteBackend,
{
    const __GOM_DELETE_TABLE: &'static str;

    fn __gom_delete_version(&self) -> Option<i64> {
        None
    }

    fn __gom_delete_version_predicate(_expected: Option<i64>) -> String {
        String::new()
    }
}

/// The delete payload's result. Root field errors use the outer GraphQL result.
#[doc(hidden)]
pub enum GeneratedDeleteOutcome<'ctx, T, B: OrmBackend> {
    NotFound,
    WriteFailed(async_graphql::Error),
    Deleted { row: T, db: &'ctx Database<B> },
}

/// Run an ordinary generated delete through commit. The resolver calls its
/// entity-specific notification with the locked preimage after this returns.
#[doc(hidden)]
pub async fn __run_generated_delete<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    expected_version: Option<i64>,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseEntity
        + DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_delete_inner(
        ctx,
        scope_arguments,
        bind_key,
        expected_version,
        |_| Ok(()),
        outcome,
    )
    .await
}

/// [`__run_generated_delete`] with a request-scoped transient input attached
/// to the write transaction before hooks run.
#[doc(hidden)]
pub async fn __run_generated_delete_with_transient<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseEntity
        + DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_delete_inner(
        ctx,
        scope_arguments,
        bind_key,
        expected_version,
        attach_transient,
        outcome,
    )
    .await
}

async fn run_generated_delete_inner<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseEntity
        + DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    if ctx.data_opt::<DependentDeleteGuard>().is_some() {
        return Err(async_graphql::Error::new(
            "Dependent delete effect plan unavailable",
        ));
    }
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Delete, scope_arguments)?;
    let write = request.__admit_entity(ctx).await?;
    let mut tx = write.begin(TransactionMode::StateMachine).await?;
    let written = async {
        attach_transient(&mut tx)?;

        // The locking read and DML must use the same bound key.
        let key = bind_key();
        let target =
            EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
        let Some(row) = write.__lock_target(ctx, &mut tx, target).await? else {
            return Ok(WriteEnd::Rollback(GeneratedDeleteOutcome::NotFound));
        };
        if expected_version.is_some() && row.__gom_delete_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }

        let entity = GeneratedWriteEntity::of::<T>();
        let authority = Some((ctx, write.authority()));
        let before = entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?;
        let action = ChangeAction::Deleted;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::Before,
            action,
            row.__gom_write_key(),
            Vec::new(),
            Some(before.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;

        let version = T::__gom_delete_version_predicate(expected_version);
        let sql = if version.is_empty() {
            std::borrow::Cow::Borrowed(T::__GOM_DELETE_BY_ID_SQL)
        } else {
            std::borrow::Cow::Owned(format!("{}{version}", T::__GOM_DELETE_BY_ID_SQL))
        };
        let values = [key];
        let image = super::repository_write::private_delete_image::<T, B>(
            &mut tx,
            T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL,
            &values,
        )
        .await
        .map_err(graphql_error_from_sqlx)?;
        outcome.write_attempted();
        match tx.execute(&sql, &values).await {
            Ok(result) if B::rows_affected(&result) == 1 => {}
            Ok(_) => {
                return Err(async_graphql::Error::new(
                    "authorized delete did not affect the exact locked row",
                ));
            }
            Err(error) => {
                return Ok(WriteEnd::Rollback(GeneratedDeleteOutcome::WriteFailed(
                    graphql_error_from_sqlx(error),
                )));
            }
        }
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            &mut tx,
            ChangeAction::Deleted,
            Some(&row),
            None,
            None,
        )
        .map_err(graphql_error_from_sqlx)?;

        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::After,
            action,
            row.__gom_write_key(),
            Vec::new(),
            Some(before),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        if !T::__gom_queue_request(
            ctx,
            &mut tx,
            ChangeAction::Deleted,
            image.as_ref(),
            &row,
            None,
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        {
            T::__gom_queue_change(&mut tx, ChangeAction::Deleted, &row)
                .await
                .map_err(graphql_error_from_sqlx)?;
        }
        Ok(WriteEnd::Commit(GeneratedDeleteOutcome::Deleted {
            row,
            db: write.db(),
        }))
    }
    .await;
    tx.finish_write(written, Some(outcome), graphql_error_from_sqlx)
        .await
}

/// The entity-specific fields and SQL values of a generated update.
#[doc(hidden)]
pub struct GeneratedUpdateAssignments {
    pub set_clauses: Vec<String>,
    pub changed_fields: Vec<&'static str>,
    pub values: Vec<SqlValue>,
}

/// Entity-specific input, version, and readback for an ordinary generated update.
#[doc(hidden)]
pub trait GeneratedUpdate:
    super::repository_write::GeneratedSingleKeyRepository<UpdateInput = Self::Input> + Sized
where
    Self::RepoBackend: WriteBackend,
{
    type Input: Clone + Send + Sync + 'static;

    const __GOM_UPDATE_TABLE: &'static str;

    fn __gom_validate_update(input: &Self::Input) -> async_graphql::Result<HashSet<&'static str>> {
        Ok(Self::__gom_client_supplied_update_fields(input))
    }

    fn __gom_build_graphql_update_assignments(
        input: &Self::Input,
    ) -> async_graphql::Result<GeneratedUpdateAssignments> {
        let (set_clauses, changed_fields, values) =
            Self::__gom_build_update_assignments(input).map_err(graphql_error_from_sqlx)?;
        Ok(GeneratedUpdateAssignments {
            set_clauses,
            changed_fields,
            values,
        })
    }

    fn __gom_update_version(&self) -> Option<i64> {
        None
    }

    fn __gom_update_version_predicate(_expected: Option<i64>) -> String {
        String::new()
    }

    fn __gom_select_update_assurance(
        &self,
        _ctx: &async_graphql::Context<'_>,
        _input: &Self::Input,
    ) -> async_graphql::Result<()> {
        Ok(())
    }
}

/// Update payload outcomes. Root field errors use the outer GraphQL result.
#[doc(hidden)]
pub enum GeneratedUpdateOutcome<'ctx, T, B: OrmBackend> {
    NotFound,
    NoFields,
    ReadbackMissing,
    WriteFailed(async_graphql::Error),
    Updated { row: T, db: &'ctx Database<B> },
}

/// Run an ordinary generated update through commit. The resolver handles its
/// entity-specific notification and GraphQL output release afterward.
#[doc(hidden)]
pub async fn __run_generated_update<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_update_inner(
        ctx,
        scope_arguments,
        bind_key,
        make_input,
        expected_version,
        |_| Ok(()),
        outcome,
    )
    .await
}

/// [`__run_generated_update`] with a request-scoped transient input attached
/// to the write transaction before `WriteInputTransform` and hooks run.
#[doc(hidden)]
pub async fn __run_generated_update_with_transient<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_update_inner(
        ctx,
        scope_arguments,
        bind_key,
        make_input,
        expected_version,
        attach_transient,
        outcome,
    )
    .await
}

async fn run_generated_update_inner<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    bind_key: impl FnOnce() -> SqlValue + Send,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    crate::graphql::input_validation::require_generated_input_validation(ctx)?;
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Update, scope_arguments)?;
    let write = request.__admit_entity(ctx).await?;
    let db = write.db();
    let mut input = make_input();
    let client_supplied = T::__gom_validate_update(&input)?;
    let mut tx = write.begin(TransactionMode::StateMachine).await?;
    let written = async {
        attach_transient(&mut tx)?;

        // Bind once so target admission, DML, and readback share the selector.
        let key = bind_key();
        let target =
            EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
        let Some(current) = write.__lock_target(ctx, &mut tx, target).await? else {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::NotFound));
        };
        if expected_version.is_some() && current.__gom_update_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }

        let entity = GeneratedWriteEntity::of::<T>();
        let authority = Some((ctx, write.authority()));
        {
            let mut write_ctx =
                WriteInputContext::graphql_in_transaction(ctx, entity.entity_name(), &mut tx);
            db.run_before_update_with_context(&mut write_ctx, Some(&current), &mut input)
                .await
                .map_err(graphql_error_from_callback)?;
        }
        T::__gom_reset_principal_key_update(&mut input);
        __apply_generated_update_fields::<B, T::Input>(
            db,
            ctx,
            entity.entity_name(),
            &current as &(dyn Any + Send + Sync),
            &mut input,
            &client_supplied,
            T::__GOM_UPDATE_FIELDS,
        )
        .await?;
        let GeneratedUpdateAssignments {
            set_clauses,
            changed_fields,
            mut values,
        } = T::__gom_build_graphql_update_assignments(&input)?;
        if set_clauses.is_empty() {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::NoFields));
        }
        current
            .__gom_require_version_headroom()
            .map_err(graphql_error_from_sqlx)?;
        current.__gom_select_update_assurance(ctx, &input)?;

        let before = entity_state_for_entity(&current).map_err(graphql_error_from_sqlx)?;
        let changes = mutation_changes(&changed_fields, &values);
        let action = ChangeAction::Updated;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::Before,
            action,
            current.__gom_write_key(),
            changes.clone(),
            Some(before.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;

        let assignments = set_clauses.join(", ");
        let version = T::__gom_update_version_predicate(expected_version);
        let raw_sql = format!(
            "{}{assignments}{}{version}",
            T::__GOM_UPDATE_PREFIX_SQL,
            T::__GOM_UPDATE_WHERE_BASE_SQL,
        );
        let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
        values.push(key.clone());
        outcome.write_attempted();
        match tx.execute(&sql, &values).await {
            Ok(result) if B::rows_affected(&result) == 1 => {}
            Ok(_) => {
                return Err(async_graphql::Error::new(
                    "authorized update did not affect the exact locked row",
                ));
            }
            Err(error) => {
                return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::WriteFailed(
                    graphql_error_from_sqlx(error),
                )));
            }
        }

        let Some(row) = super::repository_write::fetch_by_bound_id::<T, B>(
            &mut tx,
            key,
            super::repository_write::RowLockMode::ForUpdate,
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        else {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::ReadbackMissing));
        };
        tx.__ensure_written_row(
            Some(ctx),
            entity.entity_name(),
            entity.write_policy(),
            EntityAccessSurface::GraphqlMutation,
            &row,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            &mut tx,
            ChangeAction::Updated,
            Some(&current),
            Some(&row),
            Some(&changed_fields),
        )
        .map_err(graphql_error_from_sqlx)?;
        let after = entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::After,
            action,
            row.__gom_write_key(),
            changes,
            Some(before),
            Some(after),
        )
        .await
        .map_err(graphql_error_from_callback)?;
        if !T::__gom_queue_request(
            ctx,
            &mut tx,
            ChangeAction::Updated,
            Some(&current),
            &row,
            Some(changed_fields.as_slice()),
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        {
            T::__gom_queue_change_with_before(
                &mut tx,
                ChangeAction::Updated,
                Some(&current),
                &row,
                Some(changed_fields.as_slice()),
            )
            .await
            .map_err(graphql_error_from_sqlx)?;
        }
        Ok(WriteEnd::Commit(GeneratedUpdateOutcome::Updated {
            row,
            db,
        }))
    }
    .await;
    tx.finish_write(written, Some(outcome), graphql_error_from_sqlx)
        .await
}

/// Entity-specific input, version and assurance parts of a generated
/// composite-key update (#1617). The key-addressed SQL comes from the
/// entity's [`super::repository_write::GeneratedCompositeKeyRepository`].
#[doc(hidden)]
pub trait GeneratedCompositeUpdate:
    super::repository_write::GeneratedCompositeKeyRepository<UpdateInput = Self::Input>
    + GeneratedWriteConfig<Backend = Self::RepoBackend>
    + Sized
where
    Self::RepoBackend: WriteBackend,
{
    type Input: Clone + Send + Sync + 'static;

    /// The complete-key predicate the locking read binds the key values to.
    fn __gom_key_predicate() -> &'static str;

    /// Validate the input and report which fields the client supplied.
    fn __gom_validate_update(input: &Self::Input) -> async_graphql::Result<HashSet<&'static str>>;

    fn __gom_build_graphql_update_assignments(
        input: &Self::Input,
    ) -> async_graphql::Result<GeneratedUpdateAssignments> {
        let (set_clauses, changed_fields, values) =
            Self::__gom_build_update_assignments(input).map_err(graphql_error_from_sqlx)?;
        Ok(GeneratedUpdateAssignments {
            set_clauses,
            changed_fields,
            values,
        })
    }

    fn __gom_update_version(&self) -> Option<i64> {
        None
    }

    /// The expected-version predicate appended after the key and headroom
    /// guard of the composite `UPDATE`.
    fn __gom_update_version_expectation(_expected: Option<i64>) -> String {
        String::new()
    }

    fn __gom_select_update_assurance(
        &self,
        _ctx: &async_graphql::Context<'_>,
        _input: &Self::Input,
    ) -> async_graphql::Result<()> {
        Ok(())
    }
}

/// Entity-specific version parts of a generated composite-key delete (#1617).
#[doc(hidden)]
pub trait GeneratedCompositeDelete:
    super::repository_write::GeneratedCompositeKeyRepository
    + GeneratedWriteConfig<Backend = Self::RepoBackend>
    + Sized
where
    Self::RepoBackend: WriteBackend,
{
    /// The complete-key predicate the locking read binds the key values to.
    fn __gom_key_predicate() -> &'static str;

    fn __gom_delete_version(&self) -> Option<i64> {
        None
    }

    fn __gom_delete_version_predicate(_expected: Option<i64>) -> String {
        String::new()
    }
}

/// Run a generated composite-key update through commit: one pinned
/// transaction locks the row the complete key selects, checks it, runs the
/// input transform and hooks, writes it by the exact key and reads it back.
#[doc(hidden)]
pub async fn __run_generated_composite_update<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_composite_update_inner(
        ctx,
        scope_arguments,
        key,
        make_input,
        expected_version,
        |_| Ok(()),
        outcome,
    )
    .await
}

/// [`__run_generated_composite_update`] with a request-scoped transient input
/// attached to the write transaction before `WriteInputTransform` and hooks run.
#[doc(hidden)]
pub async fn __run_generated_composite_update_with_transient<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_composite_update_inner(
        ctx,
        scope_arguments,
        key,
        make_input,
        expected_version,
        attach_transient,
        outcome,
    )
    .await
}

async fn run_generated_composite_update_inner<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    make_input: impl FnOnce() -> T::Input + Send,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedUpdateOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeUpdate<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    crate::graphql::input_validation::require_generated_input_validation(ctx)?;
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Update, scope_arguments)?;
    let write = request.__admit_entity(ctx).await?;
    let db = write.db();
    let mut input = make_input();
    let client_supplied = T::__gom_validate_update(&input)?;
    let mut tx = write.begin(TransactionMode::StateMachine).await?;
    let written = async {
        attach_transient(&mut tx)?;

        // Bind once so target admission, DML, and readback share the key.
        let key_values = T::__gom_key_values(&key);
        let target =
            EntityQuery::<T, B>::new().where_values(T::__gom_key_predicate(), key_values.clone());
        let Some(current) = write.__lock_target(ctx, &mut tx, target).await? else {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::NotFound));
        };
        if expected_version.is_some() && current.__gom_update_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }

        let entity = GeneratedWriteEntity::of::<T>();
        let authority = Some((ctx, write.authority()));
        {
            let mut write_ctx =
                WriteInputContext::graphql_in_transaction(ctx, entity.entity_name(), &mut tx);
            db.run_before_update_with_context(&mut write_ctx, Some(&current), &mut input)
                .await
                .map_err(graphql_error_from_callback)?;
        }
        __apply_generated_update_fields::<B, T::Input>(
            db,
            ctx,
            entity.entity_name(),
            &current as &(dyn Any + Send + Sync),
            &mut input,
            &client_supplied,
            T::__GOM_UPDATE_FIELDS,
        )
        .await?;
        let GeneratedUpdateAssignments {
            set_clauses,
            changed_fields,
            mut values,
        } = T::__gom_build_graphql_update_assignments(&input)?;
        if set_clauses.is_empty() {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::NoFields));
        }
        current
            .__gom_require_version_headroom()
            .map_err(graphql_error_from_sqlx)?;
        current.__gom_select_update_assurance(ctx, &input)?;

        let before = entity_state_for_entity(&current).map_err(graphql_error_from_sqlx)?;
        let changes = mutation_changes(&changed_fields, &values);
        let action = ChangeAction::Updated;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::Before,
            action,
            current.__gom_write_key(),
            changes.clone(),
            Some(before.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;

        let assignments = set_clauses.join(", ");
        let version = T::__gom_update_version_expectation(expected_version);
        let raw_sql = format!(
            "{}{assignments}{}{version}",
            T::__GOM_COMPOSITE_UPDATE_PREFIX_SQL,
            T::__GOM_COMPOSITE_UPDATE_WHERE_SQL,
        );
        let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
        values.extend(key_values);
        outcome.write_attempted();
        match tx.execute(&sql, &values).await {
            Ok(result) if B::rows_affected(&result) == 1 => {}
            Ok(_) => {
                return Err(async_graphql::Error::new(
                    "authorized update did not affect the exact locked row",
                ));
            }
            Err(error) => {
                return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::WriteFailed(
                    graphql_error_from_sqlx(error),
                )));
            }
        }

        let Some(row) = super::repository_write::composite_fetch_by_key_locking::<T, B>(
            &mut tx,
            &key,
            super::repository_write::RowLockMode::ForUpdate,
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        else {
            return Ok(WriteEnd::Rollback(GeneratedUpdateOutcome::ReadbackMissing));
        };
        tx.__ensure_written_row(
            Some(ctx),
            entity.entity_name(),
            entity.write_policy(),
            EntityAccessSurface::GraphqlMutation,
            &row,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            &mut tx,
            ChangeAction::Updated,
            Some(&current),
            Some(&row),
            Some(&changed_fields),
        )
        .map_err(graphql_error_from_sqlx)?;
        let after = entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::After,
            action,
            row.__gom_write_key(),
            changes,
            Some(before),
            Some(after),
        )
        .await
        .map_err(graphql_error_from_callback)?;
        if !T::__gom_queue_request(
            ctx,
            &mut tx,
            ChangeAction::Updated,
            Some(&current),
            &row,
            Some(changed_fields.as_slice()),
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        {
            T::__gom_queue_change_with_before(
                &mut tx,
                ChangeAction::Updated,
                Some(&current),
                &row,
                Some(changed_fields.as_slice()),
            )
            .await
            .map_err(graphql_error_from_sqlx)?;
        }
        Ok(WriteEnd::Commit(GeneratedUpdateOutcome::Updated {
            row,
            db,
        }))
    }
    .await;
    tx.finish_write(written, Some(outcome), graphql_error_from_sqlx)
        .await
}

/// Run a generated composite-key delete through commit: one pinned
/// transaction locks the row the complete key selects, checks it, runs the
/// hooks and deletes it by the exact key.
#[doc(hidden)]
pub async fn __run_generated_composite_delete<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    expected_version: Option<i64>,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_composite_delete_inner(
        ctx,
        scope_arguments,
        key,
        expected_version,
        |_| Ok(()),
        outcome,
    )
    .await
}

/// [`__run_generated_composite_delete`] with a request-scoped transient input
/// attached to the write transaction before hooks run.
#[doc(hidden)]
pub async fn __run_generated_composite_delete_with_transient<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    run_generated_composite_delete_inner(
        ctx,
        scope_arguments,
        key,
        expected_version,
        attach_transient,
        outcome,
    )
    .await
}

async fn run_generated_composite_delete_inner<'ctx, T, B>(
    ctx: &async_graphql::Context<'ctx>,
    scope_arguments: &[(&str, &str)],
    key: T::Key,
    expected_version: Option<i64>,
    attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    outcome: &MutationOutcomeTracker,
) -> async_graphql::Result<GeneratedDeleteOutcome<'ctx, T, B>>
where
    B: WriteBackend,
    T: DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedCompositeDelete<RepoBackend = B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static,
{
    if ctx.data_opt::<DependentDeleteGuard>().is_some() {
        return Err(async_graphql::Error::new(
            "Dependent delete effect plan unavailable",
        ));
    }
    let request =
        __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Delete, scope_arguments)?;
    let write = request.__admit_entity(ctx).await?;
    let mut tx = write.begin(TransactionMode::StateMachine).await?;
    let written = async {
        attach_transient(&mut tx)?;

        // The locking read and DML bind the same key values.
        let key_values = T::__gom_key_values(&key);
        let target =
            EntityQuery::<T, B>::new().where_values(T::__gom_key_predicate(), key_values.clone());
        let Some(row) = write.__lock_target(ctx, &mut tx, target).await? else {
            return Ok(WriteEnd::Rollback(GeneratedDeleteOutcome::NotFound));
        };
        if expected_version.is_some() && row.__gom_delete_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }

        let entity = GeneratedWriteEntity::of::<T>();
        let authority = Some((ctx, write.authority()));
        let before = entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?;
        let action = ChangeAction::Deleted;
        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::Before,
            action,
            row.__gom_write_key(),
            Vec::new(),
            Some(before.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;

        let version = T::__gom_delete_version_predicate(expected_version);
        let sql = if version.is_empty() {
            std::borrow::Cow::Borrowed(T::__GOM_DELETE_BY_KEY_SQL)
        } else {
            std::borrow::Cow::Owned(format!("{}{version}", T::__GOM_DELETE_BY_KEY_SQL))
        };
        let image = super::repository_write::private_delete_image::<T, B>(
            &mut tx,
            T::__GOM_SELECT_BY_KEY_FOR_UPDATE_SQL,
            &key_values,
        )
        .await
        .map_err(graphql_error_from_sqlx)?;
        outcome.write_attempted();
        match tx.execute(&sql, &key_values).await {
            Ok(result) if B::rows_affected(&result) == 1 => {}
            Ok(_) => {
                return Err(async_graphql::Error::new(
                    "authorized delete did not affect the exact locked row",
                ));
            }
            Err(error) => {
                return Ok(WriteEnd::Rollback(GeneratedDeleteOutcome::WriteFailed(
                    graphql_error_from_sqlx(error),
                )));
            }
        }
        <T as GeneratedWriteConfig>::__gom_note_relation_write(
            &mut tx,
            ChangeAction::Deleted,
            Some(&row),
            None,
            None,
        )
        .map_err(graphql_error_from_sqlx)?;

        tx.__run_generated_write_hook(
            &entity,
            authority,
            MutationPhase::After,
            action,
            row.__gom_write_key(),
            Vec::new(),
            Some(before),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        if !T::__gom_queue_request(
            ctx,
            &mut tx,
            ChangeAction::Deleted,
            image.as_ref(),
            &row,
            None,
        )
        .await
        .map_err(graphql_error_from_sqlx)?
        {
            T::__gom_queue_change(&mut tx, ChangeAction::Deleted, &row)
                .await
                .map_err(graphql_error_from_sqlx)?;
        }
        Ok(WriteEnd::Commit(GeneratedDeleteOutcome::Deleted {
            row,
            db: write.db(),
        }))
    }
    .await;
    tx.finish_write(written, Some(outcome), graphql_error_from_sqlx)
        .await
}

#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(crate) mod dependent_delete {
    use super::*;
    use crate::graphql::orm::{
        MutationLimit, StaticCommittedNotification, StaticDeleteBackend, StaticDeleteEntity,
        StaticDeleteRow, StaticDependentDeletes, StaticPreparedWrite, StaticRejection,
        StaticWriteCompletion, StaticWriteResult,
    };

    /// Check dependent-delete (`SET NULL`) GraphQL update fields in declaration
    /// order. Unlike ordinary single-row updates, a denied field always refuses
    /// instead of silently clearing the field, even when
    /// `FieldPolicy::ignore_denied_field_write` is enabled.
    async fn check_dependent_update_fields<B: OrmBackend, I>(
        db: &Database<B>,
        ctx: &async_graphql::Context<'_>,
        entity: &'static str,
        current: &(dyn Any + Send + Sync),
        input: &I,
        supplied: &HashSet<&'static str>,
        fields: &[GeneratedUpdateField<I>],
    ) -> async_graphql::Result<()> {
        for field in fields {
            if !field.graphql_check.applies(field.name, supplied) {
                continue;
            }
            let Some(value) = (field.value)(input) else {
                continue;
            };
            let allowed = db
                .check_field_write(
                    ctx,
                    entity,
                    field.name,
                    field.policy,
                    Some(current),
                    Some(value),
                )
                .await
                .map_err(graphql_error_from_callback)?;
            if !allowed {
                return Err(async_graphql::Error::new("Dependent delete refused"));
            }
        }
        Ok(())
    }

    /// Outcome of a generated GraphQL root delete on a `dependent_deletes`
    /// entity. Root field errors use the outer GraphQL result.
    #[doc(hidden)]
    pub enum GeneratedDependentDeleteOutcome {
        NotFound,
        Rejected(StaticRejection),
        Deleted,
    }

    /// Entity-specific hooks for an opted-in `dependent_deletes` entity.
    ///
    /// Both direct root deletes and planned dependent cascade/set-null steps
    /// delegate request admission, entity admission, target locking, field
    /// policy checks, hooks, DML, post-image checks, and event queueing to
    /// runtime pipeline helpers through this trait.
    #[doc(hidden)]
    pub trait GeneratedDependentWrite<B: StaticDeleteBackend>:
        DatabaseEntity
        + DatabaseRls
        + Entity
        + FromSqlRow<B>
        + GeneratedDelete<RepoBackend = B, Backend = B>
        + GeneratedUpdate<RepoBackend = B, Backend = B>
        + StaticDeleteEntity<B>
        + serde::Serialize
        + Clone
        + Send
        + Sync
        + 'static
    where
        <Self as GeneratedUpdate>::Input: Clone,
    {
        const __GOM_HAS_NOTIFY: bool;
        const __GOM_UPDATE_TRANSIENT_ARGUMENT: Option<&'static str> = None;
        const __GOM_DEPENDENT_UPDATE_FIELDS: &'static [GeneratedUpdateField<
            <Self as GeneratedUpdate>::Input,
        >];

        fn __gom_dependent_key(&self) -> SqlValue;

        fn __gom_dependent_delete_scope_arguments(&self) -> Vec<(&'static str, String)> {
            Vec::new()
        }

        fn __gom_dependent_update_scope_arguments(&self) -> Vec<(&'static str, String)> {
            Vec::new()
        }

        fn __gom_dependent_null_input(
            nulls: Vec<String>,
        ) -> async_graphql::Result<<Self as GeneratedUpdate>::Input>;

        fn __gom_dependent_reset_principal_keys(_input: &mut <Self as GeneratedUpdate>::Input) {}

        fn __gom_dependent_build_update_assignments(
            input: &<Self as GeneratedUpdate>::Input,
        ) -> async_graphql::Result<GeneratedUpdateAssignments>;

        fn __gom_dependent_notify<'a>(
            self,
            _ctx: &'a async_graphql::Context<'_>,
            _db: &'a Database<B>,
            _action: ChangeAction,
        ) -> impl Future<Output = async_graphql::Result<()>> + Send + 'a {
            std::future::ready(Ok(()))
        }
    }

    fn rejection_from_code(code: OrmErrorCode, message: &str) -> StaticRejection {
        StaticRejection::new(message, Some(code.as_str().to_owned()))
    }

    fn rejection_from_graphql_error(error: async_graphql::Error) -> StaticRejection {
        let code = error
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|value| match value {
                async_graphql::Value::String(code) => Some(code.clone()),
                _ => None,
            });
        StaticRejection::new(error.message, code)
    }

    /// Run a generated GraphQL root delete on a `dependent_deletes` entity.
    /// Admits the root unlocked first so denials precede graph locks and
    /// discovery, then runs the bounded dependent-delete plan.
    #[doc(hidden)]
    pub async fn __run_generated_dependent_delete<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        bind_key: impl FnOnce() -> SqlValue + Send,
        expected_version: Option<i64>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<GeneratedDependentDeleteOutcome>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        run_generated_dependent_delete_inner::<T, B, _>(
            ctx,
            scope_arguments,
            bind_key,
            expected_version,
            None::<fn(&mut MutationContext<'_, B>) -> async_graphql::Result<()>>,
            outcome,
        )
        .await
    }

    /// [`__run_generated_dependent_delete`] with a request-scoped transient
    /// input attached to the dependent-delete transaction before hooks run.
    #[doc(hidden)]
    pub async fn __run_generated_dependent_delete_with_transient<'ctx, T, B>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        bind_key: impl FnOnce() -> SqlValue + Send,
        expected_version: Option<i64>,
        attach_transient: impl FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<GeneratedDependentDeleteOutcome>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        run_generated_dependent_delete_inner::<T, B, _>(
            ctx,
            scope_arguments,
            bind_key,
            expected_version,
            Some(attach_transient),
            outcome,
        )
        .await
    }

    async fn run_generated_dependent_delete_inner<'ctx, T, B, F>(
        ctx: &async_graphql::Context<'ctx>,
        scope_arguments: &[(&str, &str)],
        bind_key: impl FnOnce() -> SqlValue + Send,
        expected_version: Option<i64>,
        attach_transient: Option<F>,
        outcome: &MutationOutcomeTracker,
    ) -> async_graphql::Result<GeneratedDependentDeleteOutcome>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
        F: FnOnce(&mut MutationContext<'_, B>) -> async_graphql::Result<()> + Send,
    {
        let request =
            __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Delete, scope_arguments)?;
        let write = request.__admit_entity(ctx).await?;
        let column = B::DIALECT.render_identifier_path(T::PRIMARY_KEY);
        let predicate = format!("{column} = {}", B::placeholder(1));
        let key = bind_key();
        let target = EntityQuery::<T, B>::new().where_clause(&predicate, key.clone());
        // The root admits its target unlocked first; the plan locks and
        // re-admits every row it writes.
        let Some(row) = write.__read_target(ctx, target).await? else {
            return Ok(GeneratedDependentDeleteOutcome::NotFound);
        };
        if expected_version.is_some() && row.__gom_delete_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }
        let registry = ctx.data::<StaticDependentDeletes<B>>()?;
        // The plan's own writes and commit are not tracked here, so an error
        // once it runs reports `unknown`.
        outcome.commit_started();
        let rejection = match attach_transient {
            Some(attach_transient) => {
                registry
                    .delete_with_transient::<T>(ctx, key, expected_version, attach_transient)
                    .await?
            }
            None => registry.delete::<T>(ctx, key, expected_version).await?,
        };
        Ok(match rejection {
            Some(rejection) => GeneratedDependentDeleteOutcome::Rejected(rejection),
            None => GeneratedDependentDeleteOutcome::Deleted,
        })
    }

    /// Select dependent rows matching `column_sql = value` within `limit`,
    /// returning boxed rows for `StaticDeleteEntity::select`.
    #[doc(hidden)]
    pub async fn __select_dependent_rows<T, B>(
        tx: &mut MutationContext<'_, B>,
        column_sql: &str,
        value: SqlValue,
        limit: usize,
    ) -> async_graphql::Result<Vec<StaticDeleteRow>>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        let clause = format!("{column_sql} = {}", B::placeholder(1));
        let limit = MutationLimit::new(limit as u32)
            .map_err(|_| async_graphql::Error::new("Dependent delete refused"))?;
        let rows = EntityQuery::<T, B>::new()
            .where_values(&clause, vec![value])
            .fetch_bounded_mutation_sentinel_in_transaction(tx, limit)
            .await
            .map_err(graphql_error_from_sqlx)?;
        Ok(rows
            .into_iter()
            .map(|entity| StaticDeleteRow {
                key: entity.__gom_dependent_key(),
                entity: Arc::new(entity),
            })
            .collect())
    }

    /// Prepare one row in a dependent-delete plan: a cascade/root delete when
    /// `nulls` is empty, or a `SET NULL` update otherwise.
    #[doc(hidden)]
    pub async fn __prepare_dependent_write<T, B>(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_, B>,
        row: StaticDeleteRow,
        nulls: Vec<String>,
        expected: Option<i64>,
    ) -> async_graphql::Result<StaticWriteResult<Box<dyn StaticPreparedWrite<B>>>>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        let entity = row
            .entity
            .downcast_ref::<T>()
            .ok_or_else(|| async_graphql::Error::new("Dependent delete refused"))?;
        if nulls.is_empty() {
            prepare_dependent_delete::<T, B>(ctx, tx, entity, expected).await
        } else {
            let input = T::__gom_dependent_null_input(nulls)?;
            prepare_dependent_update::<T, B>(ctx, tx, entity, expected, input).await
        }
    }

    struct CommittedDependentNotification<T, B: StaticDeleteBackend> {
        entity: T,
        action: ChangeAction,
        _marker: PhantomData<fn() -> B>,
    }

    impl<T, B> StaticCommittedNotification<B> for CommittedDependentNotification<T, B>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        fn notify<'a>(
            self: Box<Self>,
            ctx: &'a async_graphql::Context<'_>,
            db: &'a Database<B>,
        ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                self.entity
                    .__gom_dependent_notify(ctx, db, self.action)
                    .await
            })
        }
    }

    struct PreparedDependentDelete<T, B: StaticDeleteBackend> {
        key: SqlValue,
        scope_arguments: Vec<(&'static str, String)>,
        expected_version: Option<i64>,
        before_state: super::super::EntityState,
        _marker: PhantomData<fn() -> (T, B)>,
    }

    async fn prepare_dependent_delete<T, B>(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_, B>,
        entity: &T,
        expected_version: Option<i64>,
    ) -> async_graphql::Result<StaticWriteResult<Box<dyn StaticPreparedWrite<B>>>>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        let scope_arguments = entity.__gom_dependent_delete_scope_arguments();
        let scope_refs: Vec<(&str, &str)> = scope_arguments
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let request =
            __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Delete, &scope_refs)?;
        let write = request.__admit_entity(ctx).await?;
        let key = entity.__gom_dependent_key();
        let target =
            EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
        let Some(locked) = write.__lock_target(ctx, tx, target).await? else {
            return Ok(StaticWriteResult::Rejected(rejection_from_code(
                OrmErrorCode::NotFound,
                "Entity not found",
            )));
        };
        if expected_version.is_some() && locked.__gom_delete_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }
        let write_entity = GeneratedWriteEntity::of::<T>();
        let before_state = entity_state_for_entity(&locked).map_err(graphql_error_from_sqlx)?;
        tx.__run_generated_write_hook(
            &write_entity,
            Some((ctx, write.authority())),
            MutationPhase::Before,
            ChangeAction::Deleted,
            locked.__gom_write_key(),
            Vec::new(),
            Some(before_state.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        Ok(StaticWriteResult::Ready(Box::new(
            PreparedDependentDelete::<T, B> {
                key,
                scope_arguments,
                expected_version,
                before_state,
                _marker: PhantomData,
            },
        )))
    }

    impl<T, B> StaticPreparedWrite<B> for PreparedDependentDelete<T, B>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        fn apply<'a>(
            self: Box<Self>,
            ctx: &'a async_graphql::Context<'_>,
            tx: &'a mut MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'a,
            async_graphql::Result<StaticWriteResult<StaticWriteCompletion<B>>>,
        > {
            Box::pin(async move {
                let Self {
                    key,
                    scope_arguments,
                    expected_version,
                    before_state,
                    ..
                } = *self;
                // Recheck the direct GraphQL authority immediately before SQL:
                // earlier dependent hooks may have revoked a later grant.
                let scope_refs: Vec<(&str, &str)> = scope_arguments
                    .iter()
                    .map(|(name, value)| (*name, value.as_str()))
                    .collect();
                let request = __admit_generated_write_request::<T>(
                    ctx,
                    GeneratedWriteKind::Delete,
                    &scope_refs,
                )?;
                let write = request.__admit_entity(ctx).await?;
                let target =
                    EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
                let Some(locked) = write.__lock_target(ctx, tx, target).await? else {
                    return Ok(StaticWriteResult::Rejected(rejection_from_code(
                        OrmErrorCode::NotFound,
                        "Entity not found",
                    )));
                };
                if expected_version.is_some() && locked.__gom_delete_version() != expected_version {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
                }

                let version = T::__gom_delete_version_predicate(expected_version);
                let sql = if version.is_empty() {
                    std::borrow::Cow::Borrowed(T::__GOM_DELETE_BY_ID_SQL)
                } else {
                    std::borrow::Cow::Owned(format!("{}{version}", T::__GOM_DELETE_BY_ID_SQL))
                };
                let values = [key];
                let image = super::super::repository_write::private_delete_image::<T, B>(
                    tx,
                    T::__GOM_SELECT_BY_ID_FOR_UPDATE_SQL,
                    &values,
                )
                .await
                .map_err(graphql_error_from_sqlx)?;
                match tx.execute(&sql, &values).await {
                    Ok(result) if B::rows_affected(&result) == 1 => {}
                    Ok(_) => {
                        return Err(async_graphql::Error::new(
                            "authorized delete did not affect the exact locked row",
                        ));
                    }
                    Err(error) => {
                        return Ok(StaticWriteResult::Rejected(rejection_from_graphql_error(
                            graphql_error_from_sqlx(error),
                        )));
                    }
                }
                <T as GeneratedWriteConfig>::__gom_note_relation_write(
                    tx,
                    ChangeAction::Deleted,
                    Some(&locked),
                    None,
                    None,
                )
                .map_err(graphql_error_from_sqlx)?;

                let write_entity = GeneratedWriteEntity::of::<T>();
                tx.__run_generated_write_hook(
                    &write_entity,
                    Some((ctx, write.authority())),
                    MutationPhase::After,
                    ChangeAction::Deleted,
                    locked.__gom_write_key(),
                    Vec::new(),
                    Some(before_state),
                    None,
                )
                .await
                .map_err(graphql_error_from_callback)?;
                if !T::__gom_queue_request(
                    ctx,
                    tx,
                    ChangeAction::Deleted,
                    image.as_ref(),
                    &locked,
                    None,
                )
                .await
                .map_err(graphql_error_from_sqlx)?
                {
                    T::__gom_queue_change(tx, ChangeAction::Deleted, &locked)
                        .await
                        .map_err(graphql_error_from_sqlx)?;
                }
                let notification = T::__GOM_HAS_NOTIFY.then(|| {
                    Box::new(CommittedDependentNotification::<T, B> {
                        entity: locked,
                        action: ChangeAction::Deleted,
                        _marker: PhantomData,
                    }) as Box<dyn StaticCommittedNotification<B>>
                });
                Ok(StaticWriteResult::Ready(notification))
            })
        }
    }

    struct PreparedDependentUpdate<T, B: StaticDeleteBackend>
    where
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        key: SqlValue,
        scope_arguments: Vec<(&'static str, String)>,
        expected_version: Option<i64>,
        before_state: super::super::EntityState,
        changed_fields: Vec<&'static str>,
        changes: Vec<super::super::MutationFieldValue>,
        set_clauses: Vec<String>,
        values: Vec<SqlValue>,
        authorized_input: <T as GeneratedUpdate>::Input,
        _marker: PhantomData<fn() -> B>,
    }

    async fn prepare_dependent_update<T, B>(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_, B>,
        entity: &T,
        expected_version: Option<i64>,
        mut input: <T as GeneratedUpdate>::Input,
    ) -> async_graphql::Result<StaticWriteResult<Box<dyn StaticPreparedWrite<B>>>>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        crate::graphql::input_validation::require_generated_input_validation(ctx)?;
        if let Some(argument) = T::__GOM_UPDATE_TRANSIENT_ARGUMENT {
            crate::graphql::orm::__refuse_transient_variable_defaults(ctx, argument)?;
        }
        let scope_arguments = entity.__gom_dependent_update_scope_arguments();
        let scope_refs: Vec<(&str, &str)> = scope_arguments
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let request =
            __admit_generated_write_request::<T>(ctx, GeneratedWriteKind::Update, &scope_refs)?;
        let write = request.__admit_entity(ctx).await?;
        let db = write.db();
        let client_supplied = T::__gom_validate_update(&input)?;
        let key = entity.__gom_dependent_key();
        let target =
            EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
        let Some(current) = write.__lock_target(ctx, tx, target).await? else {
            return Ok(StaticWriteResult::Rejected(rejection_from_code(
                OrmErrorCode::NotFound,
                "Entity not found",
            )));
        };
        if expected_version.is_some() && current.__gom_update_version() != expected_version {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
        }

        let write_entity = GeneratedWriteEntity::of::<T>();
        {
            let mut write_ctx =
                WriteInputContext::graphql_in_transaction(ctx, write_entity.entity_name(), tx);
            db.run_before_update_with_context(&mut write_ctx, Some(&current), &mut input)
                .await
                .map_err(graphql_error_from_callback)?;
        }
        T::__gom_dependent_reset_principal_keys(&mut input);
        let authorized_input = input.clone();
        check_dependent_update_fields(
            db,
            ctx,
            write_entity.entity_name(),
            &current,
            &input,
            &client_supplied,
            T::__GOM_DEPENDENT_UPDATE_FIELDS,
        )
        .await?;
        let GeneratedUpdateAssignments {
            set_clauses,
            changed_fields,
            values,
        } = T::__gom_dependent_build_update_assignments(&input)?;
        if set_clauses.is_empty() {
            return Ok(StaticWriteResult::Rejected(rejection_from_code(
                OrmErrorCode::InvalidInput,
                "No fields to update",
            )));
        }
        current
            .__gom_require_version_headroom()
            .map_err(graphql_error_from_sqlx)?;
        current.__gom_select_update_assurance(ctx, &input)?;

        let before_state = entity_state_for_entity(&current).map_err(graphql_error_from_sqlx)?;
        let changes = mutation_changes(&changed_fields, &values);
        tx.__run_generated_write_hook(
            &write_entity,
            Some((ctx, write.authority())),
            MutationPhase::Before,
            ChangeAction::Updated,
            current.__gom_write_key(),
            changes.clone(),
            Some(before_state.clone()),
            None,
        )
        .await
        .map_err(graphql_error_from_callback)?;
        Ok(StaticWriteResult::Ready(Box::new(
            PreparedDependentUpdate::<T, B> {
                key,
                scope_arguments,
                expected_version,
                before_state,
                changed_fields,
                changes,
                set_clauses,
                values,
                authorized_input,
                _marker: PhantomData,
            },
        )))
    }

    impl<T, B> StaticPreparedWrite<B> for PreparedDependentUpdate<T, B>
    where
        B: StaticDeleteBackend,
        T: GeneratedDependentWrite<B>,
        <T as GeneratedUpdate>::Input: Clone,
    {
        fn apply<'a>(
            self: Box<Self>,
            ctx: &'a async_graphql::Context<'_>,
            tx: &'a mut MutationContext<'_, B>,
        ) -> futures::future::BoxFuture<
            'a,
            async_graphql::Result<StaticWriteResult<StaticWriteCompletion<B>>>,
        > {
            Box::pin(async move {
                let Self {
                    key,
                    scope_arguments,
                    expected_version,
                    before_state,
                    changed_fields,
                    changes,
                    set_clauses,
                    mut values,
                    authorized_input,
                    ..
                } = *self;
                // Recheck direct GraphQL authority and field write policies
                // immediately before SQL; transforms and Before hooks ran once.
                crate::graphql::input_validation::require_generated_input_validation(ctx)?;
                if let Some(argument) = T::__GOM_UPDATE_TRANSIENT_ARGUMENT {
                    crate::graphql::orm::__refuse_transient_variable_defaults(ctx, argument)?;
                }
                let scope_refs: Vec<(&str, &str)> = scope_arguments
                    .iter()
                    .map(|(name, value)| (*name, value.as_str()))
                    .collect();
                let request = __admit_generated_write_request::<T>(
                    ctx,
                    GeneratedWriteKind::Update,
                    &scope_refs,
                )?;
                let write = request.__admit_entity(ctx).await?;
                let db = write.db();
                let recheck_supplied = T::__gom_validate_update(&authorized_input)?;
                let target =
                    EntityQuery::<T, B>::new().where_clause(T::__GOM_PK_PREDICATE_SQL, key.clone());
                let Some(current) = write.__lock_target(ctx, tx, target).await? else {
                    return Ok(StaticWriteResult::Rejected(rejection_from_code(
                        OrmErrorCode::NotFound,
                        "Entity not found",
                    )));
                };
                if expected_version.is_some() && current.__gom_update_version() != expected_version
                {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict).into_graphql_error());
                }
                let write_entity = GeneratedWriteEntity::of::<T>();
                check_dependent_update_fields(
                    db,
                    ctx,
                    write_entity.entity_name(),
                    &current,
                    &authorized_input,
                    &recheck_supplied,
                    T::__GOM_DEPENDENT_UPDATE_FIELDS,
                )
                .await?;

                let assignments = set_clauses.join(", ");
                let version = T::__gom_update_version_predicate(expected_version);
                let raw_sql = format!(
                    "{}{assignments}{}{version}",
                    T::__GOM_UPDATE_PREFIX_SQL,
                    T::__GOM_UPDATE_WHERE_BASE_SQL,
                );
                let sql = B::DIALECT.normalize_sql_cow(&raw_sql, 1);
                values.push(key.clone());
                match tx.execute(&sql, &values).await {
                    Ok(result) if B::rows_affected(&result) == 1 => {}
                    Ok(_) => {
                        return Err(async_graphql::Error::new(
                            "authorized update did not affect the exact locked row",
                        ));
                    }
                    Err(error) => {
                        return Ok(StaticWriteResult::Rejected(rejection_from_graphql_error(
                            graphql_error_from_sqlx(error),
                        )));
                    }
                }

                let Some(row) = crate::graphql::orm::repository_write::fetch_by_bound_id::<T, B>(
                    tx,
                    key,
                    crate::graphql::orm::repository_write::RowLockMode::ForUpdate,
                )
                .await
                .map_err(graphql_error_from_sqlx)?
                else {
                    return Ok(StaticWriteResult::Rejected(rejection_from_code(
                        OrmErrorCode::NotFound,
                        "Entity not found after update",
                    )));
                };
                tx.__ensure_written_row(
                    Some(ctx),
                    write_entity.entity_name(),
                    write_entity.write_policy(),
                    EntityAccessSurface::GraphqlMutation,
                    &row,
                )
                .await
                .map_err(graphql_error_from_callback)?;
                <T as GeneratedWriteConfig>::__gom_note_relation_write(
                    tx,
                    ChangeAction::Updated,
                    Some(&current),
                    Some(&row),
                    Some(&changed_fields),
                )
                .map_err(graphql_error_from_sqlx)?;
                let after_state =
                    Some(entity_state_for_entity(&row).map_err(graphql_error_from_sqlx)?);
                tx.__run_generated_write_hook(
                    &write_entity,
                    Some((ctx, write.authority())),
                    MutationPhase::After,
                    ChangeAction::Updated,
                    row.__gom_write_key(),
                    changes,
                    Some(before_state),
                    after_state,
                )
                .await
                .map_err(graphql_error_from_callback)?;
                if !T::__gom_queue_request(
                    ctx,
                    tx,
                    ChangeAction::Updated,
                    Some(&current),
                    &row,
                    Some(changed_fields.as_slice()),
                )
                .await
                .map_err(graphql_error_from_sqlx)?
                {
                    T::__gom_queue_change_with_before(
                        tx,
                        ChangeAction::Updated,
                        Some(&current),
                        &row,
                        Some(changed_fields.as_slice()),
                    )
                    .await
                    .map_err(graphql_error_from_sqlx)?;
                }
                let notification = T::__GOM_HAS_NOTIFY.then(|| {
                    Box::new(CommittedDependentNotification::<T, B> {
                        entity: row,
                        action: ChangeAction::Updated,
                        _marker: PhantomData,
                    }) as Box<dyn StaticCommittedNotification<B>>
                });
                Ok(StaticWriteResult::Ready(notification))
            })
        }
    }
}

/// The entity a generated write names in its policy decisions and hook events.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct GeneratedWriteEntity {
    type_id: std::any::TypeId,
    entity_name: &'static str,
    table_name: &'static str,
    metadata: fn() -> &'static EntityMetadata,
    field_policies: fn() -> &'static [RepositoryFieldPolicyDef],
}

impl GeneratedWriteEntity {
    /// The entity `T`, as its own declaration names it.
    #[doc(hidden)]
    pub fn of<T: Entity + 'static>() -> Self {
        Self {
            type_id: std::any::TypeId::of::<T>(),
            entity_name: T::entity_name(),
            table_name: <T as DatabaseEntity>::TABLE_NAME,
            metadata: T::metadata,
            field_policies: T::repository_field_policies,
        }
    }

    pub(super) fn entity_name(&self) -> &'static str {
        self.entity_name
    }

    pub(super) fn table_name(&self) -> &'static str {
        self.table_name
    }

    pub(super) fn metadata(&self) -> &'static EntityMetadata {
        (self.metadata)()
    }

    pub(super) fn field_policies(&self) -> &'static [RepositoryFieldPolicyDef] {
        (self.field_policies)()
    }

    fn write_policy(&self) -> Option<&'static str> {
        self.metadata().write_policy
    }

    fn is(&self, other: &Self) -> bool {
        self.type_id == other.type_id
    }

    fn is_type<T: 'static>(&self) -> bool {
        self.type_id == std::any::TypeId::of::<T>()
    }

    /// Admit a bulk write that a repository call and a generated GraphQL root
    /// share: the entity write policy on the caller's surface, then the
    /// row-policy provider check. Returns that surface.
    ///
    /// A request is refused unless its authority is the one a bulk admission
    /// of this entity earned under that request on `db`.
    #[doc(hidden)]
    pub async fn __admit_bulk<B: OrmBackend>(
        &self,
        db: &Database<B>,
        request: Option<__GeneratedWriteRequestAuthority<'_, '_>>,
    ) -> crate::Result<EntityAccessSurface> {
        let surface = if let Some((ctx, authority)) = request {
            if !authority.is_pending_bulk(self, ctx, db) {
                return Err(mismatch_error());
            }
            EntityAccessSurface::GraphqlMutation
        } else {
            EntityAccessSurface::Repository
        };
        db.ensure_entity_access(
            request.map(|(ctx, _)| ctx),
            self.entity_name,
            self.write_policy(),
            EntityAccessKind::Write,
            surface,
        )
        .await
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        db.ensure_row_write_provider(self.entity_name, self.write_policy())
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        Ok(surface)
    }
}

/// The request, root field and field context an admission ran under.
struct RequestBinding {
    /// Kept alive so its address identifies the request for as long as the
    /// binding exists.
    env: async_graphql::context::QueryEnv,
    /// The response key of the root field being resolved.
    root: Option<String>,
    /// Where the root field's selection is in the request document. A
    /// nested child's synthetic field is placed at its root's selection, so
    /// two selections of one root field, each with its own children, differ.
    selection: async_graphql::Pos,
    /// The name of the admitted field: the root field, or the synthetic
    /// create field of a nested child row.
    field: String,
}

fn root_key<'a>(ctx: &'a async_graphql::Context<'_>) -> Option<&'a str> {
    let mut node = ctx.path_node.as_ref()?;
    while let Some(parent) = node.parent {
        node = parent;
    }
    match node.segment {
        async_graphql::QueryPathSegment::Name(name) => Some(name),
        async_graphql::QueryPathSegment::Index(_) => None,
    }
}

impl RequestBinding {
    fn of(ctx: &async_graphql::Context<'_>) -> Self {
        Self {
            env: ctx.query_env.clone(),
            root: root_key(ctx).map(str::to_owned),
            selection: ctx.item.pos,
            field: ctx.field().name().to_owned(),
        }
    }

    /// Whether `ctx` belongs to the same request and root field selection.
    fn shares_root(&self, ctx: &async_graphql::Context<'_>) -> bool {
        std::ptr::eq::<async_graphql::context::QueryEnvInner>(&*self.env, &**ctx.query_env)
            && self.root.as_deref() == root_key(ctx)
            && self.selection == ctx.item.pos
    }

    fn is(&self, ctx: &async_graphql::Context<'_>) -> bool {
        self.shares_root(ctx) && self.field == ctx.field().name()
    }
}

/// One invocation of a root field: what a root's request admission starts,
/// its nested children inherit and the transaction its admission begins
/// carries. Its identity is its allocation, which every admission, authority
/// and transaction of the invocation keeps alive.
#[derive(Default)]
pub(super) struct Invocation {
    /// Whether the root's admission has begun the invocation's transaction.
    begun: AtomicBool,
}

/// What an authority has been issued for.
enum Admitted {
    /// No target admission has been attempted.
    Pending,
    /// A target admission claimed the authority and has not finished.
    Claimed,
    /// An upsert looked its conflict key up in `transaction` and found
    /// `row`; the row write decision is still to be asked.
    Looked {
        transaction: u64,
        key: UpsertKey,
        row: Option<Box<dyn Any + Send + Sync>>,
    },
    /// The target admission admitted nothing, failed or was abandoned, or
    /// the authority was detached before one: it can no longer be issued.
    Inert,
    /// A row the write creates: a create, or an upsert whose key found no
    /// row. `transaction` is the admitting transaction; a create has none
    /// and dispatches in the transaction that carries its invocation. `key`
    /// is the conflict key an upsert looked up: its events must carry it.
    NewRow {
        transaction: Option<u64>,
        key: Option<UpsertKey>,
        phases: u8,
    },
    /// Existing rows admitted in `transaction`, by hook event id, with the
    /// phases each has dispatched.
    Rows {
        transaction: u64,
        rows: HashMap<String, u8>,
    },
}

/// One target admission attempt of an authority, claimed before the
/// attempt's first await. Until it completes, and for good unless it does,
/// no other attempt and no dispatch is accepted.
pub(super) struct Claim<'a> {
    authority: &'a GeneratedWriteAuthority,
    completed: bool,
}

impl Claim<'_> {
    fn complete(mut self, admitted: Admitted) {
        *self.authority.admitted() = admitted;
        self.completed = true;
    }

    /// Target admission of a bulk write succeeded in `transaction` for the
    /// rows with these hook event ids: issue the authority for exactly those
    /// rows. No row issues nothing.
    pub(super) fn __complete_bulk_targets(
        self,
        transaction: u64,
        rows: impl Iterator<Item = String>,
    ) {
        let rows: HashMap<String, u8> = rows.map(|row| (row, 0)).collect();
        if !rows.is_empty() {
            self.complete(Admitted::Rows { transaction, rows });
        }
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.completed {
            *self.authority.admitted() = Admitted::Inert;
        }
    }
}

const BEFORE: u8 = 1;
const AFTER: u8 = 2;

/// Proof that this pipeline admitted one invocation of one request to run
/// one generated write of one entity on one `Database`, on the
/// `GraphqlMutation` surface. It has no public constructor, and hook
/// dispatch honours it only once it is issued, in the transaction and for
/// the rows it was issued for (see the module documentation).
#[doc(hidden)]
pub struct GeneratedWriteAuthority {
    entity: GeneratedWriteEntity,
    kind: GeneratedWriteKind,
    request: RequestBinding,
    invocation: Arc<Invocation>,
    /// The `Database` handle the entity was admitted on.
    database: crate::db::HandleIdentity,
    admitted: Mutex<Admitted>,
}

impl GeneratedWriteAuthority {
    fn admitted(&self) -> std::sync::MutexGuard<'_, Admitted> {
        self.admitted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether this authority was earned for `entity` under the request and
    /// field of `ctx`, on `db`.
    fn binds<B: OrmBackend>(
        &self,
        entity: &GeneratedWriteEntity,
        ctx: &async_graphql::Context<'_>,
        db: &Database<B>,
    ) -> bool {
        self.entity.is(entity) && self.request.is(ctx) && self.database == db.handle_identity()
    }

    /// Whether this is the bulk admission of `entity` under the request of
    /// `ctx`, on `db`, before its target admission.
    fn is_pending_bulk<B: OrmBackend>(
        &self,
        entity: &GeneratedWriteEntity,
        ctx: &async_graphql::Context<'_>,
        db: &Database<B>,
    ) -> bool {
        self.kind.is_bulk()
            && self.binds(entity, ctx, db)
            && matches!(*self.admitted(), Admitted::Pending)
    }

    /// Claim the authority for the attempt `accepts` admits, or refuse: only
    /// a state `accepts` takes is claimed, and the check and the claim are
    /// one step, so of two concurrent attempts one is refused.
    fn claim<T>(
        &self,
        accepts: impl FnOnce(Admitted) -> Result<T, Admitted>,
    ) -> Option<(Claim<'_>, T)> {
        let mut admitted = self.admitted();
        match accepts(std::mem::replace(&mut *admitted, Admitted::Claimed)) {
            Ok(taken) => Some((
                Claim {
                    authority: self,
                    completed: false,
                },
                taken,
            )),
            Err(unchanged) => {
                *admitted = unchanged;
                None
            }
        }
    }

    /// [`Self::claim`] of an authority no target admission has attempted.
    fn claim_pending(&self) -> Option<Claim<'_>> {
        self.claim(|admitted| match admitted {
            Admitted::Pending => Ok(()),
            other => Err(other),
        })
        .map(|(claim, ())| claim)
    }

    /// Before a bulk write selects its targets: claim the pending bulk
    /// admission of `T` under the request of `ctx`, on `db`, which must be
    /// the transaction's `Database`.
    pub(super) fn __claim_bulk_targets<T: Entity + 'static, B: OrmBackend>(
        &self,
        ctx: &async_graphql::Context<'_>,
        db: &Database<B>,
        transaction_db: &Database<B>,
    ) -> crate::Result<Claim<'_>> {
        (self.kind.is_bulk()
            && db.handle_identity() == transaction_db.handle_identity()
            && self.binds(&GeneratedWriteEntity::of::<T>(), ctx, db))
        .then(|| self.claim_pending())
        .flatten()
        .ok_or_else(mismatch_error)
    }

    /// Admit one hook dispatch of the row `id`: the authority must be earned
    /// for `entity` under the request and field of `ctx`, on the
    /// transaction's `Database`, and issued in this transaction for that row
    /// and an event that reports `action`; a create must dispatch in the
    /// transaction that carries its invocation, and the row an upsert
    /// creates must carry, in `changes`, the conflict key its lookup used.
    /// Each row dispatches each phase once.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn __require_dispatch<B: OrmBackend>(
        &self,
        entity: &GeneratedWriteEntity,
        ctx: &async_graphql::Context<'_>,
        transaction_db: &Database<B>,
        transaction: u64,
        transaction_invocation: Option<&Arc<Invocation>>,
        phase: &MutationPhase,
        action: ChangeAction,
        id: &str,
        changes: &[super::MutationFieldValue],
    ) -> async_graphql::Result<()> {
        if !self.binds(entity, ctx, transaction_db) {
            return Err(mismatch());
        }
        let phase = match phase {
            MutationPhase::Before => BEFORE,
            MutationPhase::After => AFTER,
        };
        let dispatched = match &mut *self.admitted() {
            Admitted::Pending | Admitted::Claimed | Admitted::Looked { .. } | Admitted::Inert => {
                None
            }
            Admitted::NewRow {
                transaction: admitting,
                key,
                phases,
            } => {
                let admitted = match admitting {
                    Some(admitting) => *admitting == transaction,
                    // A create: the transaction must carry this invocation.
                    None => transaction_invocation
                        .is_some_and(|carried| Arc::ptr_eq(carried, &self.invocation)),
                };
                // The row an upsert creates carries the conflict key its
                // lookup missed on.
                let carries_key = key.as_ref().is_none_or(|key| {
                    key.iter().all(|(column, value)| {
                        let mut values = changes.iter().filter(|change| change.field == *column);
                        values
                            .next()
                            .is_some_and(|change| match (&change.value, value) {
                                (super::SqlValue::Float(actual), super::SqlValue::Float(bound)) => {
                                    actual.to_bits() == bound.to_bits()
                                }
                                (super::SqlValue::Json(actual), super::SqlValue::Json(bound)) => {
                                    // SQLite and SQL Server bind the serialized text.
                                    // JSON equality can hide differences such as -0.0.
                                    matches!(
                                        (serde_json::to_vec(actual), serde_json::to_vec(bound)),
                                        (Ok(actual_bytes), Ok(bound_bytes)) if actual_bytes == bound_bytes
                                    )
                                }
                                (actual, bound) => actual == bound,
                            })
                            && values.next().is_none()
                    })
                });
                // A new row's After follows its Before.
                (action == ChangeAction::Created
                    && admitted
                    && carries_key
                    && (phase == BEFORE || *phases & BEFORE != 0))
                    .then_some(phases)
            }
            Admitted::Rows {
                transaction: admitting,
                rows,
            } => (self.kind.existing_row_action() == Some(action) && *admitting == transaction)
                .then(|| rows.get_mut(id))
                .flatten(),
        }
        .filter(|phases| **phases & phase == 0)
        .map(|phases| *phases |= phase);
        dispatched.ok_or_else(mismatch)
    }
}

/// The request of a generated GraphQL write and the authority of its
/// admission. A repository write passes `None` where one is expected.
#[doc(hidden)]
pub type __GeneratedWriteRequestAuthority<'a, 'ctx> = (
    &'a async_graphql::Context<'ctx>,
    &'a GeneratedWriteAuthority,
);

/// A request that passed request admission for one operation of one entity
/// on the backend `B`. It has no public constructor.
#[doc(hidden)]
#[must_use]
pub struct GeneratedWriteRequest<B: OrmBackend> {
    entity: GeneratedWriteEntity,
    kind: GeneratedWriteKind,
    request: RequestBinding,
    invocation: Arc<Invocation>,
    /// Finds the database of the admitted entity: its own root set's handle,
    /// never one looked up by backend type in a multi-source schema.
    database: RequestDatabaseLookup<B>,
    /// Whether entity admission requires an [`EntityPolicy`](super::EntityPolicy) provider.
    requires_entity_policy: bool,
    /// The backend whose RLS request context was checked.
    _backend: PhantomData<fn() -> B>,
}

/// The request-database lookup of one entity.
type RequestDatabaseLookup<B> =
    for<'r, 'c> fn(&'r async_graphql::Context<'c>) -> async_graphql::Result<&'c Database<B>>;

fn admit_request<T>(
    ctx: &async_graphql::Context<'_>,
    kind: GeneratedWriteKind,
    scope_arguments: &[(&str, &str)],
    invocation: Arc<Invocation>,
) -> async_graphql::Result<GeneratedWriteRequest<T::Backend>>
where
    T: DatabaseRls + Entity + GeneratedWriteConfig + 'static,
{
    let operation = T::__gom_write_operation(kind).ok_or_else(mismatch)?;
    let _auth_subject = crate::graphql::auth::enforce_resolver_auth(ctx, operation.auth_mode)?;
    super::__ensure_entity_rls_request_context::<T, T::Backend>(ctx, <T as Entity>::entity_name())?;
    operation.scopes.enforce(ctx, scope_arguments)?;
    // The operation's own coordinate, whatever field is being resolved: a
    // nested child row enforces its entity's create root, a dependent-delete
    // step its entity's delete or update root, and a resolver that is not
    // the operation's root cannot substitute its own requirement.
    crate::graphql::assurance::enforce_operation_assurance(
        ctx,
        GraphqlOperationKind::Mutation,
        operation.field_name,
    )?;
    Ok(GeneratedWriteRequest {
        entity: GeneratedWriteEntity::of::<T>(),
        kind,
        request: RequestBinding::of(ctx),
        invocation,
        database: crate::db::request_entity_database::<T, T::Backend>,
        requires_entity_policy: T::__GOM_REQUIRES_ENTITY_POLICY,
        _backend: PhantomData,
    })
}

/// Request admission of the generated write `kind` of `T`, on `T`'s own
/// backend, in this order: resolver authentication, the RLS request context
/// of `T`, the operation's declared scopes, then the assurance declared for
/// the operation's own root field. It starts a new invocation.
///
/// The backend, the authentication mode, the scope declarations and the
/// operation's coordinate come from `T`'s [`GeneratedWriteConfig`]. Upsert
/// requires a generated upsert root. The caller supplies `scope_arguments`,
/// the request's values of the scalar arguments a scope template names.
#[doc(hidden)]
pub fn __admit_generated_write_request<T>(
    ctx: &async_graphql::Context<'_>,
    kind: GeneratedWriteKind,
    scope_arguments: &[(&str, &str)],
) -> async_graphql::Result<GeneratedWriteRequest<T::Backend>>
where
    T: DatabaseRls + Entity + GeneratedWriteConfig + 'static,
{
    admit_request::<T>(ctx, kind, scope_arguments, Arc::default())
}

/// [`__admit_generated_write_request`] for a child row of a nested create:
/// the create of `T` under the child's own synthetic field context `ctx`,
/// admitted through the admission of its parent's create. The child inherits
/// the parent's invocation, shares its backend, and must belong to the
/// parent's request and root field.
#[doc(hidden)]
pub fn __admit_generated_nested_create_request<T>(
    ctx: &async_graphql::Context<'_>,
    parent: &GeneratedWriteAdmission<'_, T::Backend>,
) -> async_graphql::Result<GeneratedWriteRequest<T::Backend>>
where
    T: DatabaseRls + Entity + GeneratedWriteConfig + 'static,
{
    let parent = &parent.authority;
    if parent.kind != GeneratedWriteKind::Create || !parent.request.shares_root(ctx) {
        return Err(mismatch());
    }
    admit_request::<T>(
        ctx,
        GeneratedWriteKind::Create,
        &[],
        parent.invocation.clone(),
    )
}

/// Which step of entity admission refused.
enum EntityRefusal {
    /// The request is not the one request admission ran under.
    Request(async_graphql::Error),
    /// The entity write policy.
    Entity(async_graphql::Error),
    /// The row-policy provider check.
    Provider(async_graphql::Error),
}

impl<B: OrmBackend> GeneratedWriteRequest<B> {
    async fn admit<'a>(
        self,
        ctx: &async_graphql::Context<'_>,
        db: &'a Database<B>,
    ) -> Result<GeneratedWriteAdmission<'a, B>, EntityRefusal> {
        let Self {
            entity,
            kind,
            request,
            invocation,
            database: _,
            requires_entity_policy,
            _backend,
        } = self;
        if !request.is(ctx) {
            return Err(EntityRefusal::Request(mismatch()));
        }
        if requires_entity_policy && db.entity_policy().is_none() {
            return Err(EntityRefusal::Provider(
                OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                    .with_internal(format!(
                        "composite-key entity {} generates GraphQL writes but no entity policy provider is registered",
                        entity.entity_name
                    ))
                    .into_graphql_error(),
            ));
        }
        let auth_context = ctx.data_opt::<DbAuthContext>().cloned();
        db.ensure_entity_access(
            Some(ctx),
            entity.entity_name,
            entity.write_policy(),
            EntityAccessKind::Write,
            EntityAccessSurface::GraphqlMutation,
        )
        .await
        .map_err(EntityRefusal::Entity)?;
        db.ensure_row_write_provider(entity.entity_name, entity.write_policy())
            .map_err(EntityRefusal::Provider)?;
        Ok(GeneratedWriteAdmission {
            db,
            auth_context,
            sqlite_no_wait: sqlite_no_wait(Some(ctx)),
            authority: GeneratedWriteAuthority {
                entity,
                kind,
                request,
                invocation,
                database: db.handle_identity(),
                admitted: Mutex::new(if kind == GeneratedWriteKind::Create {
                    // A create has no target: its admission is complete here.
                    Admitted::NewRow {
                        transaction: None,
                        key: None,
                        phases: 0,
                    }
                } else {
                    Admitted::Pending
                }),
            },
        })
    }

    /// Entity admission of a single-row write, on the request's `Database`
    /// of the admitted backend and under the field context request admission
    /// ran under. Every refusal is the root field's error.
    ///
    /// A nested child row is admitted this way under its own synthetic field
    /// context, which carries the `Database` of its parent's request.
    #[doc(hidden)]
    pub async fn __admit_entity<'a>(
        self,
        ctx: &async_graphql::Context<'a>,
    ) -> async_graphql::Result<GeneratedWriteAdmission<'a, B>> {
        if self.kind.is_bulk() {
            return Err(mismatch());
        }
        let db = (self.database)(ctx)?;
        self.admit(ctx, db).await.map_err(|refusal| match refusal {
            EntityRefusal::Request(error) => error,
            EntityRefusal::Entity(error) | EntityRefusal::Provider(error) => {
                graphql_error_from_callback(error)
            }
        })
    }

    /// Entity admission of a bulk write. A policy refusal is the inner error,
    /// which the root answers as a `success: false` payload; a request with
    /// no `Database` is the root field's error.
    #[doc(hidden)]
    pub async fn __admit_entity_bulk<'a>(
        self,
        ctx: &async_graphql::Context<'a>,
    ) -> async_graphql::Result<Result<GeneratedWriteAdmission<'a, B>, async_graphql::Error>> {
        if !self.kind.is_bulk() {
            return Err(mismatch());
        }
        let db = (self.database)(ctx)?;
        match self.admit(ctx, db).await {
            Ok(admission) => Ok(Ok(admission)),
            Err(EntityRefusal::Request(error)) => Err(error),
            Err(EntityRefusal::Provider(error)) => Ok(Err(error)),
            Err(EntityRefusal::Entity(error)) => Ok(Err(graphql_error_from_callback(error))),
        }
    }
}

pub(super) fn sqlite_no_wait(ctx: Option<&async_graphql::Context<'_>>) -> bool {
    #[cfg(feature = "sqlite")]
    return ctx.is_some_and(|ctx| ctx.data_opt::<crate::db::SqliteMutationNoWait>().is_some());
    #[cfg(not(feature = "sqlite"))]
    {
        let _ = ctx;
        false
    }
}

/// A request admitted to write one entity: its `Database`, the database auth
/// context of the request, and the authority its hooks may present once it
/// is issued.
#[doc(hidden)]
pub struct GeneratedWriteAdmission<'a, B: OrmBackend> {
    db: &'a Database<B>,
    auth_context: Option<DbAuthContext>,
    authority: GeneratedWriteAuthority,
    sqlite_no_wait: bool,
}

impl<'a, B: OrmBackend> GeneratedWriteAdmission<'a, B> {
    #[doc(hidden)]
    pub fn db(&self) -> &'a Database<B> {
        self.db
    }

    #[doc(hidden)]
    pub fn auth_context(&self) -> Option<&DbAuthContext> {
        self.auth_context.as_ref()
    }

    /// The admission's authority. Hook dispatch refuses it until it is
    /// issued: at once for a create, by target admission otherwise.
    #[doc(hidden)]
    pub fn authority(&self) -> &GeneratedWriteAuthority {
        &self.authority
    }

    /// The authority alone, for a row that is written after its admission
    /// goes out of scope (a prepared nested child). Target admission needs
    /// the admission, so an authority detached before it can never be
    /// issued.
    #[doc(hidden)]
    pub fn into_authority(self) -> GeneratedWriteAuthority {
        {
            let mut admitted = self.authority.admitted();
            if !matches!(*admitted, Admitted::NewRow { .. } | Admitted::Rows { .. }) {
                *admitted = Admitted::Inert;
            }
        }
        self.authority
    }

    /// Begin the write transaction of this admission's invocation under the
    /// request's database auth context. An invocation begins one, which
    /// carries it: the creates of the invocation, its nested children
    /// included, dispatch in it.
    #[doc(hidden)]
    pub async fn begin(
        &self,
        mode: TransactionMode,
    ) -> async_graphql::Result<MutationContext<'a, B>>
    where
        B: WriteBackend,
    {
        self.begin_with(MutationContext::begin_generated(
            self.db,
            mode,
            self.auth_context.as_ref(),
            self.sqlite_no_wait,
        ))
        .await
    }

    async fn begin_with(
        &self,
        begin: impl std::future::Future<Output = crate::Result<MutationContext<'a, B>>> + Send,
    ) -> async_graphql::Result<MutationContext<'a, B>>
    where
        B: WriteBackend,
    {
        let invocation = &self.authority.invocation;
        if invocation.begun.swap(true, Ordering::AcqRel) {
            return Err(mismatch());
        }
        let mut transaction = begin.await.map_err(graphql_error_from_sqlx)?;
        transaction.__carry_write_invocation(invocation.clone());
        Ok(transaction)
    }

    /// Whether this is an admission of one of `kinds` for the entity `T`
    /// under the request and field of `ctx`, and `transaction_db`, when
    /// given, is the admitted `Database`.
    fn admits<T: 'static>(
        &self,
        ctx: &async_graphql::Context<'_>,
        transaction_db: Option<&Database<B>>,
        kinds: &[GeneratedWriteKind],
    ) -> bool {
        let authority = &self.authority;
        kinds.contains(&authority.kind)
            && authority.entity.is_type::<T>()
            && authority.request.is(ctx)
            && transaction_db.is_none_or(|db| db.handle_identity() == authority.database)
    }

    /// Claim this admission's one target admission, of one of `kinds` for
    /// the entity `T` under the request and field of `ctx`, in a transaction
    /// on the admitted `Database`; or a refusal. The claim is taken before
    /// the caller's first await.
    fn claim_target<T: 'static>(
        &self,
        ctx: &async_graphql::Context<'_>,
        transaction_db: &Database<B>,
        kinds: &[GeneratedWriteKind],
    ) -> async_graphql::Result<Claim<'_>> {
        self.admits::<T>(ctx, Some(transaction_db), kinds)
            .then(|| self.authority.claim_pending())
            .flatten()
            .ok_or_else(mismatch)
    }

    /// The authority of the existing row `row`, admitted in `transaction`.
    fn row<T: GeneratedWriteConfig>(transaction: u64, row: &T) -> Admitted {
        Admitted::Rows {
            transaction,
            rows: HashMap::from([(row.__gom_write_key(), 0)]),
        }
    }

    /// Target admission of a single-row update or delete: lock the row
    /// `query` selects, narrowed by the write-target prefilter, then classify
    /// it. An admitted row issues the authority for that row in this
    /// transaction. An admission admits one target, once.
    ///
    /// `None` means the row is absent, filtered out, or neither readable nor
    /// writable by the caller. The three are indistinguishable to the client.
    #[doc(hidden)]
    pub async fn __lock_target<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        hook_ctx: &mut MutationContext<'_, B>,
        query: EntityQuery<T, B>,
    ) -> async_graphql::Result<Option<T>>
    where
        B: WriteBackend,
        T: Entity
            + DatabaseEntity
            + GeneratedWriteConfig<Backend = B>
            + FromSqlRow<B>
            + Clone
            + Send
            + Sync
            + 'static,
    {
        let claim = self.claim_target::<T>(
            ctx,
            hook_ctx.__base_database(),
            &[GeneratedWriteKind::Update, GeneratedWriteKind::Delete],
        )?;
        let row = Box::pin(super::with_write_target_prefilter(
            self.db,
            Some(ctx),
            query,
        ))
        .await
        .map_err(graphql_error_from_callback)?
        .fetch_one_for_write_in_transaction(hook_ctx)
        .await
        .map_err(graphql_error_from_sqlx)?;
        let row = self.classify(ctx, row).await?;
        if let Some(row) = &row {
            claim.complete(Self::row(hook_ctx.__identity(), row));
        }
        Ok(row)
    }

    /// [`Self::__lock_target`] without a transaction or a lock, under the
    /// request's database auth context. A dependent-delete root admits its
    /// target this way; its plan locks and admits each row again before
    /// writing. It claims and issues nothing.
    #[doc(hidden)]
    pub async fn __read_target<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        query: EntityQuery<T, B>,
    ) -> async_graphql::Result<Option<T>>
    where
        B: WriteBackend,
        T: Entity + DatabaseEntity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        if !(self.admits::<T>(
            ctx,
            None,
            &[GeneratedWriteKind::Update, GeneratedWriteKind::Delete],
        ) && matches!(*self.authority.admitted(), Admitted::Pending))
        {
            return Err(mismatch());
        }
        let row = Box::pin(super::with_write_target_prefilter(
            self.db,
            Some(ctx),
            query,
        ))
        .await
        .map_err(graphql_error_from_callback)?
        .fetch_one_with_auth(self.db, self.auth_context.as_ref())
        .await
        .map_err(graphql_error_from_sqlx)?;
        self.classify(ctx, row).await
    }

    /// The first step of an upsert's target admission: the locked lookup of
    /// the conflict key of `input` in `hook_ctx`, which the pipeline runs
    /// itself, through the lookup the entity generates for its own backend.
    /// It returns the row the key found and keeps it for
    /// [`Self::__admit_upsert_target`], which decides the branch from it.
    /// An admission looks its key up once.
    #[doc(hidden)]
    pub async fn __lookup_upsert_target<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        hook_ctx: &mut MutationContext<'_, B>,
        input: &T::Input,
    ) -> async_graphql::Result<Option<T>>
    where
        B: WriteBackend,
        T: GeneratedUpsertLookup<Backend = B> + Clone + Send + Sync + 'static,
    {
        let claim = self.claim_target::<T>(
            ctx,
            hook_ctx.__base_database(),
            &[GeneratedWriteKind::Upsert],
        )?;
        let transaction = hook_ctx.__identity();
        let (row, key) = T::__gom_upsert_lookup(hook_ctx, input)
            .await
            .map_err(graphql_error_from_sqlx)?;
        claim.complete(Admitted::Looked {
            transaction,
            key,
            row: row
                .clone()
                .map(|row| Box::new(row) as Box<dyn Any + Send + Sync>),
        });
        Ok(row)
    }

    /// The second step of an upsert's target admission: the row write
    /// decision on the row [`Self::__lookup_upsert_target`] found, if any.
    /// Success issues the authority for the branch the lookup decided, in
    /// the lookup's transaction: an update of that row, or, when the key
    /// found no row, the create of a row that carries that key.
    #[doc(hidden)]
    pub async fn __admit_upsert_target<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
    ) -> async_graphql::Result<()>
    where
        T: GeneratedWriteConfig<Backend = B> + Send + Sync + 'static,
    {
        let (claim, (transaction, key, row)) = self
            .admits::<T>(ctx, None, &[GeneratedWriteKind::Upsert])
            .then(|| {
                self.authority.claim(|admitted| match admitted {
                    Admitted::Looked {
                        transaction,
                        key,
                        row,
                    } => Ok((transaction, key, row)),
                    other => Err(other),
                })
            })
            .flatten()
            .ok_or_else(mismatch)?;
        let Some(row) = row else {
            claim.complete(Admitted::NewRow {
                transaction: Some(transaction),
                key: Some(key),
                phases: 0,
            });
            return Ok(());
        };
        let row = row.downcast_ref::<T>().ok_or_else(mismatch)?;
        let entity = &self.authority.entity;
        self.db
            .ensure_writable_row(
                Some(ctx),
                entity.entity_name,
                entity.write_policy(),
                EntityAccessSurface::GraphqlMutation,
                row as &(dyn Any + Send + Sync),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        claim.complete(Self::row(transaction, row));
        Ok(())
    }

    async fn classify<T>(
        &self,
        ctx: &async_graphql::Context<'_>,
        row: Option<T>,
    ) -> async_graphql::Result<Option<T>>
    where
        T: Send + Sync + 'static,
    {
        let Some(row) = row else {
            return Ok(None);
        };
        let entity = &self.authority.entity;
        let metadata = entity.metadata();
        let admitted = self
            .db
            .authorize_write_target(
                Some(ctx),
                entity.entity_name,
                metadata.read_policy,
                metadata.write_policy,
                EntityAccessSurface::GraphqlMutation,
                &row as &(dyn std::any::Any + Send + Sync),
            )
            .await
            .map_err(graphql_error_from_callback)?;
        Ok(admitted.then_some(row))
    }
}

#[cfg(all(
    test,
    feature = "sqlite",
    not(any(feature = "postgres", feature = "_mssql"))
))]
#[path = "write_pipeline_authority_tests.rs"]
mod write_pipeline_authority_tests;
