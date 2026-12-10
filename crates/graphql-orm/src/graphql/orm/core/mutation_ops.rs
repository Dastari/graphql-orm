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
        ) -> &'a mut <B::Database as sqlx::Database>::Connection
        where
            B: super::super::SqlxBackend + WriteBackend,
        {
            match tx {
                WriteTransaction::Borrowed(tx) => borrowed(tx),
                // The bound for Transaction<'tx> cannot express the separate
                // 'static instantiation without restricting the method.
                WriteTransaction::Owned(tx) => (tx as &mut dyn Any)
                    .downcast_mut::<sqlx::Transaction<'static, B::Database>>()
                    .expect("an owned SQLx write transaction must use the SQLx driver type")
                    .as_mut(),
            }
        }

        self.mode.require_write()?;
        Ok(connection::<B>(&mut self.tx, sqlx::Transaction::as_mut))
    }
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationHook<B: WriteBackend = DefaultWriteBackend>: Send + Sync {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_, B>,
        event: &'a MutationEvent,
    ) -> futures::future::BoxFuture<'a, async_graphql::Result<()>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextInsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    type CreateInput;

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
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextUpsert<B: WriteBackend = DefaultWriteBackend>: Sized {
    type UpsertInput;

    fn upsert_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::UpsertInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<UpsertOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextUpdateById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;
    type UpdateInput;

    fn update_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;
    type UpdateInput;

    fn update_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextCompareAndSwap<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;
    type Expected;
    type UpdateInput;

    fn compare_and_swap_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
        expected_version: i64,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<ConditionalUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextDeleteById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;

    fn delete_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;

    fn delete_where_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<i64>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextFindById<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Id;

    fn find_by_id_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        id: &'a Self::Id,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextFindByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;

    fn find_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextUpdateByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;
    type UpdateInput;

    fn update_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<Option<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextDeleteByKey<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;

    fn delete_by_key_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
    ) -> futures::future::BoxFuture<'a, crate::Result<bool>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextInsertIfAbsent<B: WriteBackend = DefaultWriteBackend>: Sized {
    type CreateInput;

    fn insert_if_absent_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        input: Self::CreateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<InsertIfAbsentOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextBoundedUpdateWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;
    type UpdateInput;

    fn update_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        input: Self::UpdateInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextBoundedDeleteWhere<B: WriteBackend = DefaultWriteBackend>: Sized {
    type WhereInput;

    fn delete_where_bounded_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        where_input: Self::WhereInput,
        limit: MutationLimit,
    ) -> futures::future::BoxFuture<'a, crate::Result<BoundedMutationOutcome>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextPredicateUpdate<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Key;
    type Expected;
    type UpdateInput;

    fn update_if_in_mutation_context<'a>(
        hook_ctx: &'a mut MutationContext<'_, B>,
        key: &'a Self::Key,
        expected: Self::Expected,
        input: Self::UpdateInput,
    ) -> futures::future::BoxFuture<'a, crate::Result<PredicateUpdateOutcome<Self>>>;
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub trait MutationContextKeysetPage<B: WriteBackend = DefaultWriteBackend>: Sized {
    type Filter;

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
