use super::super::query::{ChangeAction, DatabaseFilter, Entity, EntityQuery, FromSqlRow};
use super::super::sqlite_write_lease::leased_write_unsupported;
use super::RetentionContext;
use super::helpers::entity_state_for_entity;
use super::mutation_context::{CommitOnlyError, MutationContext, PostCommit, WriteTransaction};
use super::mutation_ops::{MutationContextInsert, RetentionPurge};
use super::mutation_query::MutationQuery;
use super::mutation_types::{
    MutationEvent, MutationLimit, MutationPhase, RetentionPurgeEvent, RetentionPurgeOutcome,
};
use super::policies::{EntityAccessKind, EntityAccessSurface};
use std::any::Any;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'tx, B> RetentionContext<'tx, B>
where
    B: super::super::TransactionBackend,
{
    pub(crate) fn new(mutation: MutationContext<'tx, B>) -> Self {
        Self {
            mutation,
            poisoned: false,
        }
    }

    async fn clear_context(&mut self) -> crate::Result<()> {
        match &mut self.mutation.tx {
            WriteTransaction::Borrowed(tx) => B::clear_retention_context(tx).await,
            WriteTransaction::Owned(tx) => B::clear_retention_context(tx).await,
            // `Database::retention_transaction` always borrows its transaction.
            WriteTransaction::Leased(_) => Err(leased_write_unsupported()),
        }
    }

    /// Commit, or roll back without sending `COMMIT` when the context is
    /// poisoned or cannot be cleared.
    pub(crate) async fn commit_only(mut self) -> Result<PostCommit<B>, CommitOnlyError> {
        if self.poisoned {
            // Explicitly clear the retention context and roll back the
            // transaction before returning, without masking the poisoned error.
            let _ = self.clear_context().await;
            let _ = self.mutation.rollback().await;
            return Err(CommitOnlyError::BeforeCommit(sqlx::Error::Protocol(
                "retention transaction cannot commit after a failed maintenance operation"
                    .to_string(),
            )));
        }
        if let Err(error) = self.clear_context().await {
            let _ = self.mutation.rollback().await;
            return Err(CommitOnlyError::BeforeCommit(error));
        }
        self.mutation.commit_only().await
    }

    #[cfg(test)]
    pub(crate) async fn commit_and_emit(self) -> crate::Result<()> {
        let db = self.mutation.db.clone();
        let post = self
            .commit_only()
            .await
            .map_err(CommitOnlyError::into_inner)?;
        MutationContext::<B>::run_post_commit(&db, post).await;
        Ok(())
    }

    pub(crate) async fn rollback(mut self) -> crate::Result<()> {
        let _ = self.clear_context().await;
        self.mutation.rollback().await
    }

    pub(crate) fn write_refused(&self) -> bool {
        self.mutation.write_refused()
    }

    /// Append a row through the entity's normal generated insert path.
    ///
    /// This enables a host schema to record a separate redacted purge fact in
    /// the same atomic transaction without assigning application-specific
    /// audit semantics to the ORM.
    ///
    /// # Errors
    ///
    /// Returns an ORM error when authorization, transforms, hooks, generated
    /// SQL execution, or row decoding fails. The surrounding retention
    /// transaction is then rolled back when that error is returned.
    pub async fn insert<T>(
        &mut self,
        input: <T as MutationContextInsert<B>>::CreateInput,
    ) -> crate::Result<T>
    where
        T: MutationContextInsert<B> + Entity,
    {
        self.mutation.insert::<T>(input).await
    }

    /// Start a transaction-bound typed entity read.
    pub fn query<T>(&mut self) -> MutationQuery<'_, 'tx, T, B>
    where
        T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    {
        self.mutation.query::<T>()
    }

    /// Start a transaction-bound least-privilege projection read.
    pub fn project<P>(&mut self) -> super::super::query::TransactionProjectionQuery<'_, 'tx, P, B>
    where
        P: super::super::query::ReadProjection<B>,
    {
        self.mutation.project::<P>()
    }

    pub(super) async fn purge_inner<T>(
        &mut self,
        filter: <T as RetentionPurge<B>>::Filter,
        limit: MutationLimit,
    ) -> crate::Result<RetentionPurgeOutcome>
    where
        T: RetentionPurge<B>,
    {
        let metadata = T::metadata();
        let Some(policy) = metadata.retention_policy else {
            return Err(sqlx::Error::Protocol(
                "entity is not enabled for retention purge".to_string(),
            ));
        };
        self.mutation
            .database()?
            .ensure_entity_access(
                None,
                metadata.entity_name,
                Some(policy),
                EntityAccessKind::Write,
                EntityAccessSurface::RetentionMaintenance,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        // A declared write policy needs its row provider here too, before selection.
        self.mutation
            .database()?
            .ensure_row_write_provider(metadata.entity_name, metadata.write_policy)
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if filter.is_empty() {
            return Err(sqlx::Error::Protocol(
                "retention purge requires a non-empty typed filter".to_string(),
            ));
        }
        let query = EntityQuery::<T, B>::new().filter_with_entity_matching(&filter);
        let (rows, exact) = query
            .fetch_retention_sentinel_in_transaction(&mut self.mutation, limit)
            .await?;
        let maximum = usize::try_from(limit.get()).map_err(|_| {
            sqlx::Error::Protocol("retention purge limit conversion overflow".to_string())
        })?;
        if rows.len() > maximum {
            return Ok(RetentionPurgeOutcome::LimitExceeded {
                maximum: limit.get(),
            });
        }

        let mut states = Vec::with_capacity(rows.len());
        for entity in &rows {
            self.mutation
                .database()?
                .ensure_writable_row(
                    None,
                    metadata.entity_name,
                    metadata.write_policy,
                    EntityAccessSurface::RetentionMaintenance,
                    entity as &(dyn Any + Send + Sync),
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            let state = entity_state_for_entity(entity)?;
            self.mutation
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::Before,
                        action: ChangeAction::Deleted,
                        entity_name: metadata.entity_name,
                        table_name: metadata.table_name,
                        metadata,
                        id: entity.retention_event_id(),
                        changes: Vec::new(),
                        before_state: Some(state.clone()),
                        after_state: None,
                    },
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            states.push(state);
        }

        match &mut self.mutation.tx {
            WriteTransaction::Borrowed(tx) => B::set_retention_context(tx, T::TABLE_NAME).await?,
            WriteTransaction::Owned(tx) => B::set_retention_context(tx, T::TABLE_NAME).await?,
            WriteTransaction::Leased(_) => return Err(leased_write_unsupported()),
        }
        let (sql, values) = EntityQuery::<T, B>::new()
            .filter(&filter)
            .try_build_delete_sql()?;
        let execution = self.mutation.execute(&sql, &values).await;
        let cleared = self.clear_context().await;
        let result = execution?;
        cleared?;
        let affected = B::rows_affected(&result);
        let selected = u64::try_from(rows.len()).map_err(|_| {
            sqlx::Error::Protocol("retention purge selected-row count overflow".to_string())
        })?;
        if affected != selected {
            return Err(sqlx::Error::Protocol(format!(
                "retention purge cardinality changed: selected {}, deleted {affected}",
                rows.len(),
            )));
        }

        for ((entity, state), verified) in rows.iter().zip(states).zip(exact) {
            self.mutation
                .__run_entity_mutation_hook::<T>(
                    None,
                    &MutationEvent {
                        phase: MutationPhase::After,
                        action: ChangeAction::Deleted,
                        entity_name: metadata.entity_name,
                        table_name: metadata.table_name,
                        metadata,
                        id: entity.retention_event_id(),
                        changes: Vec::new(),
                        before_state: Some(state),
                        after_state: None,
                    },
                )
                .await
                .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            T::retention_queue_verified(&mut self.mutation, entity, verified).await?;
        }

        let affected = u32::try_from(affected).map_err(|_| {
            sqlx::Error::Protocol("retention purge affected-row count overflow".to_string())
        })?;
        self.mutation.queue_event(RetentionPurgeEvent {
            entity_name: metadata.entity_name,
            table_name: metadata.table_name,
            affected,
        });
        Ok(RetentionPurgeOutcome::Purged { affected })
    }
}
