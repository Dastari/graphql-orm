use super::super::query::{DatabaseFilter, Entity, FromSqlRow};
use super::super::{DefaultWriteBackend, WriteBackend};
use super::mutation_context::MutationContext;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use super::mutation_context::WriteTransaction;
use super::mutation_query::MutationQuery;
use super::mutation_types::{
    BoundedMutationOutcome, ConditionalUpdateOutcome, InsertIfAbsentOutcome, MutationEvent,
    MutationLimit, PredicateUpdateOutcome, UpsertOutcome,
};
use super::policies::{EntityAccessKind, EntityAccessSurface};
use super::policy_handle::{authorize_repository_row, ensure_transaction_entity_write_access};
use super::sql_value::SqlValue;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
use std::any::Any;

impl<'tx, B> MutationContext<'tx, B>
where
    B: WriteBackend,
{
    /// Insert one row built from the generated create input and return it as stored.
    ///
    /// Checks entity write access on the repository surface, then delegates to the entity's
    /// generated implementation, which applies the write-input transform, field and row
    /// write policies and mutation hooks (read from the generated insert path).
    ///
    /// # Errors
    ///
    /// Refuses with `FORBIDDEN` when entity write access is denied and fails in a read
    /// snapshot or when the generated implementation rejects the input.
    pub async fn insert<T>(
        &mut self,
        input: <T as MutationContextInsert<B>>::CreateInput,
    ) -> crate::Result<T>
    where
        T: MutationContextInsert<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::insert_in_mutation_context(self, input).await
    }

    /// Insert a row or update the existing row with the same conflict target.
    ///
    /// # Errors
    ///
    /// Requires a transaction begun with `TransactionMode::StateMachine`, and fails with a
    /// `CONFLICT` error otherwise because an absent-key decision is not fenced. Entity write
    /// access is checked as for [`Self::insert`].
    pub async fn upsert<T>(
        &mut self,
        input: <T as MutationContextUpsert<B>>::UpsertInput,
    ) -> crate::Result<UpsertOutcome<T>>
    where
        T: MutationContextUpsert<B> + Entity,
    {
        self.require_state_machine("upsert")?;
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::upsert_in_mutation_context(self, input).await
    }

    /// Update the row with primary key `id` and return it, or `None` when no row was updated.
    ///
    /// Entity write access is checked first; the generated implementation applies the
    /// write-input transform, field and row write policies and mutation hooks.
    pub async fn update_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextUpdateById<B>>::Id,
        input: <T as MutationContextUpdateById<B>>::UpdateInput,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextUpdateById<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_by_id_in_mutation_context(self, id, input).await
    }

    /// Update every row selected by `where_input` and return how many rows were updated.
    ///
    /// The match set is unbounded; use [`Self::update_where_bounded`] to refuse a write that
    /// would change more rows than expected. Entity write access is checked first.
    pub async fn update_where<T>(
        &mut self,
        where_input: <T as MutationContextUpdateWhere<B>>::WhereInput,
        input: <T as MutationContextUpdateWhere<B>>::UpdateInput,
    ) -> crate::Result<i64>
    where
        T: MutationContextUpdateWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_where_in_mutation_context(self, where_input, input).await
    }

    /// Atomically update one versioned entity when its version and typed
    /// expected predicates match.
    pub async fn compare_and_swap<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextCompareAndSwap<B>>::Id,
        expected_version: i64,
        expected: <T as MutationContextCompareAndSwap<B>>::Expected,
        input: <T as MutationContextCompareAndSwap<B>>::UpdateInput,
    ) -> crate::Result<ConditionalUpdateOutcome<T>>
    where
        T: MutationContextCompareAndSwap<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::compare_and_swap_in_mutation_context(self, id, expected_version, expected, input).await
    }

    /// Delete the row with primary key `id`. Returns `true` when a row was deleted.
    ///
    /// Entity write access is checked first; the generated implementation applies the row
    /// write policy and mutation hooks.
    pub async fn delete_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextDeleteById<B>>::Id,
    ) -> crate::Result<bool>
    where
        T: MutationContextDeleteById<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_by_id_in_mutation_context(self, id).await
    }

    /// Delete every row selected by `where_input` and return how many rows were deleted.
    ///
    /// The match set is unbounded; use [`Self::delete_where_bounded`] to refuse a delete that
    /// would remove more rows than expected. Entity write access is checked first.
    pub async fn delete_where<T>(
        &mut self,
        where_input: <T as MutationContextDeleteWhere<B>>::WhereInput,
    ) -> crate::Result<i64>
    where
        T: MutationContextDeleteWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_where_in_mutation_context(self, where_input).await
    }

    /// Start a policy-aware read of `T` on this transaction.
    ///
    /// The read uses the repository surface with no GraphQL request. See [`MutationQuery`].
    pub fn query<'a, T>(&'a mut self) -> MutationQuery<'a, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        MutationQuery::new(self)
    }

    /// Start a transaction-bound read of a macro-generated typed projection.
    /// Only the projection's declared columns are selected and decoded.
    pub fn project<'a, P>(
        &'a mut self,
    ) -> super::super::query::TransactionProjectionQuery<'a, 'tx, P, B>
    where
        P: super::super::query::ReadProjection<B>,
    {
        super::super::query::TransactionProjectionQuery::new(self)
    }

    /// Read the row with primary key `id`, or `None` when it does not exist or the caller may not
    /// read it.
    ///
    /// Checks entity read access, then the row and field read policies on the repository
    /// surface. A denied entity is an error; a hidden row is indistinguishable from a missing
    /// one.
    pub async fn find_by_id<'a, T>(
        &'a mut self,
        id: &'a <T as MutationContextFindById<B>>::Id,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextFindById<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let row = T::find_by_id_in_mutation_context(self, id).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if authorize_repository_row::<T, B>(self.__policy().view(), &row).await? {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Read a complete key through the normal policy-aware query pipeline.
    #[doc(hidden)]
    pub async fn __gom_read_snapshot_key<T>(
        &mut self,
        values: &[SqlValue],
    ) -> crate::Result<Option<T>>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        self.query::<T>()
            .matching_primary_key(values)?
            .fetch_one()
            .await
    }

    /// Find one entity by its complete generated primary-key value.
    pub async fn find_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextFindByKey<B>>::Key,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextFindByKey<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let row = T::find_by_key_in_mutation_context(self, key).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        if authorize_repository_row::<T, B>(self.__policy().view(), &row).await? {
            Ok(Some(row))
        } else {
            Ok(None)
        }
    }

    /// Update one entity selected by its complete generated key.
    pub async fn update_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextUpdateByKey<B>>::Key,
        input: <T as MutationContextUpdateByKey<B>>::UpdateInput,
    ) -> crate::Result<Option<T>>
    where
        T: MutationContextUpdateByKey<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_by_key_in_mutation_context(self, key, input).await
    }

    /// Delete one entity selected by its complete generated key.
    pub async fn delete_by_key<'a, T>(
        &'a mut self,
        key: &'a <T as MutationContextDeleteByKey<B>>::Key,
    ) -> crate::Result<bool>
    where
        T: MutationContextDeleteByKey<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_by_key_in_mutation_context(self, key).await
    }

    /// Insert unless the declared primary/unique target is already present.
    pub async fn insert_if_absent<T>(
        &mut self,
        input: <T as MutationContextInsertIfAbsent<B>>::CreateInput,
    ) -> crate::Result<InsertIfAbsentOutcome<T>>
    where
        T: MutationContextInsertIfAbsent<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::insert_if_absent_in_mutation_context(self, input).await
    }

    /// Update a typed match set only when it fits within an explicit ceiling.
    pub async fn update_where_bounded<T>(
        &mut self,
        where_input: <T as MutationContextBoundedUpdateWhere<B>>::WhereInput,
        input: <T as MutationContextBoundedUpdateWhere<B>>::UpdateInput,
        limit: MutationLimit,
    ) -> crate::Result<BoundedMutationOutcome>
    where
        T: MutationContextBoundedUpdateWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_where_bounded_in_mutation_context(self, where_input, input, limit).await
    }

    /// Delete a typed match set only when it fits within an explicit ceiling.
    pub async fn delete_where_bounded<T>(
        &mut self,
        where_input: <T as MutationContextBoundedDeleteWhere<B>>::WhereInput,
        limit: MutationLimit,
    ) -> crate::Result<BoundedMutationOutcome>
    where
        T: MutationContextBoundedDeleteWhere<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::delete_where_bounded_in_mutation_context(self, where_input, limit).await
    }

    /// Atomically update a complete key plus an additional typed predicate.
    pub async fn update_if<T>(
        &mut self,
        key: &<T as MutationContextPredicateUpdate<B>>::Key,
        expected: <T as MutationContextPredicateUpdate<B>>::Expected,
        input: <T as MutationContextPredicateUpdate<B>>::UpdateInput,
    ) -> crate::Result<PredicateUpdateOutcome<T>>
    where
        T: MutationContextPredicateUpdate<B> + Entity,
    {
        self.mode.require_write()?;
        ensure_transaction_entity_write_access::<T, B>(self.__policy().view()).await?;
        T::update_if_in_mutation_context(self, key, expected, input).await
    }

    /// Read one keyset page of `T` rows selected by `filter` on this transaction.
    ///
    /// Checks entity read access and then every returned row against the row and field read
    /// policies on the repository surface.
    ///
    /// # Errors
    ///
    /// Fails with `AUTHORIZATION_MISCONFIGURED` when a total count is requested and a row policy
    /// is registered, because a database count could include rows the policy hides. Fails with
    /// `FORBIDDEN` when any returned row is not readable.
    pub async fn keyset_page<T>(
        &mut self,
        filter: <T as MutationContextKeysetPage<B>>::Filter,
        page: crate::graphql::pagination::KeysetPageInput,
    ) -> Result<crate::graphql::pagination::Connection<T>, crate::graphql::errors::OrmPublicError>
    where
        T: MutationContextKeysetPage<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(|error| {
                crate::graphql::errors::OrmPublicError::from(
                    crate::graphql::errors::sqlx_error_from_graphql(error),
                )
            })?;
        if page.include_total_count && self.policy_database().row_policy().is_some() {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .with_internal(
                "repository keyset total counts require a database-visible row policy",
            ));
        }
        let connection = T::keyset_page_in_mutation_context(self, filter, page).await?;
        for edge in &connection.edges {
            if !authorize_repository_row::<T, B>(self.__policy().view(), &edge.node)
                .await
                .map_err(crate::graphql::errors::OrmPublicError::from)?
            {
                return Err(crate::graphql::errors::OrmPublicError::forbidden());
            }
        }
        Ok(connection)
    }

    /// Reads a bounded forward or backward keyset connection inside the
    /// current transaction.
    pub async fn keyset_connection_page<T>(
        &mut self,
        filter: <T as MutationContextKeysetConnectionPage<B>>::Filter,
        page: crate::graphql::pagination::KeysetConnectionInput,
    ) -> Result<crate::graphql::pagination::Connection<T>, crate::graphql::errors::OrmPublicError>
    where
        T: MutationContextKeysetConnectionPage<B> + Entity,
    {
        let metadata = T::metadata();
        self.__policy()
            .ensure_entity_access(
                None,
                metadata.entity_name,
                metadata.read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::Repository,
            )
            .await
            .map_err(|error| {
                crate::graphql::errors::OrmPublicError::from(
                    crate::graphql::errors::sqlx_error_from_graphql(error),
                )
            })?;
        if page.include_total_count && self.policy_database().row_policy().is_some() {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
            )
            .with_internal(
                "repository keyset total counts require a database-visible row policy",
            ));
        }
        let connection = T::keyset_connection_page_in_mutation_context(self, filter, page).await?;
        for edge in &connection.edges {
            if !authorize_repository_row::<T, B>(self.__policy().view(), &edge.node)
                .await
                .map_err(crate::graphql::errors::OrmPublicError::from)?
            {
                return Err(crate::graphql::errors::OrmPublicError::forbidden());
            }
        }
        Ok(connection)
    }
}

// Compatibility access for existing SQLx-backed generated write paths. New
// backend-neutral code uses `fetch_rows` and `execute`; MSSQL deliberately has
// no SQLx executor.
#[cfg(any(feature = "sqlite", feature = "postgres"))]
impl<'tx, B> MutationContext<'tx, B>
where
    B: super::super::SqlxBackend
        + WriteBackend<
            Transaction<'tx> = sqlx::Transaction<'tx, <B as super::super::SqlxBackend>::Database>,
        >,
{
    #[doc(hidden)]
    pub fn executor(
        &mut self,
    ) -> crate::Result<
        &mut <<B as super::super::SqlxBackend>::Database as sqlx::Database>::Connection,
    > {
        fn connection<'a, 'tx, B>(
            tx: &'a mut WriteTransaction<'tx, B>,
            borrowed: impl FnOnce(
                &'a mut B::Transaction<'tx>,
            ) -> &'a mut <B::Database as sqlx::Database>::Connection,
        ) -> crate::Result<&'a mut <B::Database as sqlx::Database>::Connection>
        where
            B: super::super::SqlxBackend + WriteBackend,
        {
            Ok(match tx {
                WriteTransaction::Borrowed(tx) => borrowed(tx),
                // The bound for Transaction<'tx> cannot express the separate
                // 'static instantiation without restricting the method.
                WriteTransaction::Owned(tx) => (tx as &mut dyn Any)
                    .downcast_mut::<sqlx::Transaction<'static, B::Database>>()
                    .expect("an owned SQLx write transaction must use the SQLx driver type")
                    .as_mut(),
                WriteTransaction::Leased(tx) => tx
                    .host_connection()?
                    .downcast_mut()
                    .expect("a leased write must use the backend's SQLx connection"),
            })
        }

        self.mode.require_write()?;
        connection::<B>(&mut self.tx, sqlx::Transaction::as_mut)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// A host callback run for every generated write, before and after the write statement.
///
/// The hook runs inside the write transaction. [`MutationEvent::phase`] says which phase it is
/// in. It receives the transaction, so nested ORM operations join the same transaction and a
/// returned error rolls the whole write back. Run external side effects through
/// [`MutationContext::defer`], which only runs them after a successful commit.
///
/// On SQLite the write holds the database's single write lock once the hook has used
/// `hook_ctx`, and in every phase that follows the write's first statement. A write through
/// another connection then fails with `database is locked` after that connection's
/// `busy_timeout`: use `hook_ctx` or [`MutationContext::defer`] instead.
pub trait MutationHook<B: WriteBackend = DefaultWriteBackend>: Send + Sync {
    /// Handle one mutation event.
    ///
    /// `ctx` is the GraphQL request that triggered the write, or `None` for a repository
    /// write. Return an error to abort and roll back the transaction.
    ///
    /// On creates for entities declaring `#[graphql_orm(auto_generated = "mssql_identity")]`,
    /// `event.id` is empty (`""`, never a fake `"0"`) in
    /// [`MutationPhase::Before`](super::mutation_types::MutationPhase::Before) and carries
    /// the server-assigned key in
    /// [`MutationPhase::After`](super::mutation_types::MutationPhase::After).
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_, B>,
        event: &'a MutationEvent,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::insert`.
///
/// Generated by the entity derive and called by `MutationContext::insert` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextInsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated create input type.
    type CreateInput;

    /// Insert one row inside `hook_ctx`'s transaction and return it. Called by `MutationContext::insert`.
    fn insert_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::CreateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Self>>;
}

/// Macro-generated capability implemented only for append-only entities that
/// explicitly declare a dedicated retention policy.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait RetentionPurge<B: super::super::TransactionBackend = DefaultWriteBackend>:
    Entity + FromSqlRow<B> + serde::Serialize + Clone + Send + Sync + 'static
{
    /// Generated typed filter belonging to this exact entity.
    type Filter: DatabaseFilter + Clone + Send + Sync + 'static;

    #[doc(hidden)]
    fn retention_event_id(&self) -> String;

    #[doc(hidden)]
    fn retention_queue_changed_event<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        entity: &'a Self,
    ) -> futures::future::BoxFuture<'a, crate::Result<()>>;

    #[doc(hidden)]
    fn retention_queue_verified<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        entity: &'a Self,
        _exact: bool,
    ) -> futures::future::BoxFuture<'a, crate::Result<()>> {
        Self::retention_queue_changed_event(hook_ctx, entity)
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::upsert`.
///
/// Generated by the entity derive and called by `MutationContext::upsert` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextUpsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated upsert input type.
    type UpsertInput;

    /// Insert or update one row inside `hook_ctx`'s transaction. Called by `MutationContext::upsert`.
    fn upsert_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::UpsertInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<UpsertOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::update_by_id`.
///
/// Generated by the entity derive and called by `MutationContext::update_by_id` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextUpdateById<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The primary-key type.
    type Id;
    /// The generated update input type.
    type UpdateInput;

    /// Update the row with primary key `id` and return it, or `None` when no row was updated. Called by `MutationContext::update_by_id`.
    fn update_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::update_where`.
///
/// Generated by the entity derive and called by `MutationContext::update_where` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated filter input type that selects rows.
    type WhereInput;
    /// The generated update input type.
    type UpdateInput;

    /// Update every row selected by `where_input` and return the number updated. Called by `MutationContext::update_where`.
    fn update_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::compare_and_swap`.
///
/// Generated by the entity derive and called by `MutationContext::compare_and_swap` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextCompareAndSwap<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The primary-key type.
    type Id;
    /// The typed predicates that must all match for the swap to apply.
    type Expected;
    /// The generated update input type.
    type UpdateInput;

    /// Update the row only when its version equals `expected_version` and `expected` matches. Called by `MutationContext::compare_and_swap`.
    fn compare_and_swap_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        expected_version: i64,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<ConditionalUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::delete_by_id`.
///
/// Generated by the entity derive and called by `MutationContext::delete_by_id` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextDeleteById<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The primary-key type.
    type Id;

    /// Delete the row with primary key `id`; `true` when a row was deleted. Called by `MutationContext::delete_by_id`.
    fn delete_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::delete_where`.
///
/// Generated by the entity derive and called by `MutationContext::delete_where` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated filter input type that selects rows.
    type WhereInput;

    /// Delete every row selected by `where_input` and return the number deleted. Called by `MutationContext::delete_where`.
    fn delete_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::find_by_id`.
///
/// Generated by the entity derive and called by `MutationContext::find_by_id` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextFindById<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The primary-key type.
    type Id;

    /// Read the row with primary key `id`, or `None` when it does not exist. Called by `MutationContext::find_by_id`, which then applies the read policies.
    fn find_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::find_by_key`.
///
/// Generated by the entity derive and called by `MutationContext::find_by_key` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextFindByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The complete generated key type: every primary-key column.
    type Key;

    /// Read the row with the complete key `key`, or `None` when it does not exist. Called by `MutationContext::find_by_key`, which then applies the read policies.
    fn find_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::update_by_key`.
///
/// Generated by the entity derive and called by `MutationContext::update_by_key` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextUpdateByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The complete generated key type: every primary-key column.
    type Key;
    /// The generated update input type.
    type UpdateInput;

    /// Update the row with the complete key `key` and return it, or `None` when no row was updated. Called by `MutationContext::update_by_key`.
    fn update_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::delete_by_key`.
///
/// Generated by the entity derive and called by `MutationContext::delete_by_key` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextDeleteByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The complete generated key type: every primary-key column.
    type Key;

    /// Delete the row with the complete key `key`; `true` when a row was deleted. Called by `MutationContext::delete_by_key`.
    fn delete_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::insert_if_absent`.
///
/// Generated by the entity derive and called by `MutationContext::insert_if_absent` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextInsertIfAbsent<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated create input type.
    type CreateInput;

    /// Insert the row unless its declared conflict target is already present. Called by `MutationContext::insert_if_absent`.
    fn insert_if_absent_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::CreateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<InsertIfAbsentOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::update_where_bounded`.
///
/// Generated by the entity derive and called by `MutationContext::update_where_bounded` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextBoundedUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated filter input type that selects rows.
    type WhereInput;
    /// The generated update input type.
    type UpdateInput;

    /// Update the selected rows only when no more than `limit` rows match; otherwise change nothing. Called by `MutationContext::update_where_bounded`.
    fn update_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::delete_where_bounded`.
///
/// Generated by the entity derive and called by `MutationContext::delete_where_bounded` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextBoundedDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated filter input type that selects rows.
    type WhereInput;

    /// Delete the selected rows only when no more than `limit` rows match; otherwise change nothing. Called by `MutationContext::delete_where_bounded`.
    fn delete_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::update_if`.
///
/// Generated by the entity derive and called by `MutationContext::update_if` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextPredicateUpdate<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The complete generated key type: every primary-key column.
    type Key;
    /// The typed predicates that must all match for the update to apply.
    type Expected;
    /// The generated update input type.
    type UpdateInput;

    /// Update the row with key `key` only when `expected` also matches. Called by `MutationContext::update_if`.
    fn update_if_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<PredicateUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
/// Capability of an entity that can be written through `MutationContext::keyset_page`.
///
/// Generated by the entity derive and called by `MutationContext::keyset_page` after it has checked entity write access. Do not implement it by hand.
pub trait MutationContextKeysetPage<B: WriteBackend = DefaultWriteBackend>: Sized {
    /// The generated typed filter.
    type Filter;

    /// Read one keyset page inside `hook_ctx`'s transaction. Called by `MutationContext::keyset_page`, which then checks every returned row.
    fn keyset_page_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        filter: Self::Filter,
        page: crate::graphql::pagination::KeysetPageInput,
    ) -> futures::future::BoxFuture<
        'a,
        Result<
            crate::graphql::pagination::Connection<Self>,
            crate::graphql::errors::OrmPublicError,
        >,
    >;
}

/// Generated repository contract for bounded bidirectional keyset reads.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextKeysetConnectionPage<B: WriteBackend = DefaultWriteBackend>:
    Sized
{
    /// Generated typed filter.
    type Filter;

    /// Reads one bounded keyset connection in an existing transaction.
    fn keyset_connection_page_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        filter: Self::Filter,
        page: crate::graphql::pagination::KeysetConnectionInput,
    ) -> futures::future::BoxFuture<
        'a,
        Result<
            crate::graphql::pagination::Connection<Self>,
            crate::graphql::errors::OrmPublicError,
        >,
    >;
}
