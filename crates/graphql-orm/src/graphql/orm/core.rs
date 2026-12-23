#[cfg(feature = "_mssql")]
mod external_create;
#[cfg(feature = "_mssql")]
pub(crate) use external_create::{ExternalClaim, ExternalProgress};
#[cfg(feature = "_mssql")]
pub use external_create::{
    ExternalCreateCommitGate, ExternalCreateDecision, ExternalCreateOutcome, ExternalCreateReceipt,
};
mod auth_context;
mod decimal;
mod helpers;
mod metadata;
mod migration_types;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod mutation_context;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod mutation_ops;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod mutation_query;
mod mutation_types;
mod policies;
mod policy_handle;
mod relation_transition;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod retention;
mod schema_model;
mod schema_snapshot;
mod sql_value;
mod transient_input;

#[cfg(test)]
mod tests;

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::query::ChangeAction;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
use super::{DefaultWriteBackend, WriteBackend};

pub use auth_context::DbAuthContext;

pub use decimal::{DecimalConfigurationError, DecimalDef, DecimalValue, DecimalValueError};

pub(crate) use helpers::record_executed_query;
pub use helpers::{
    OrmResultError, decimal_sql_value, entity_state, json_sql_value, mutation_changes, query_count,
    reset_query_count,
};
#[doc(hidden)]
pub use helpers::{
    entity_state_for_entity, entity_state_redacted, entity_state_redacted_for_entity,
    mutation_changes_for_entity,
};

pub use metadata::{
    BackupValueKind, ColumnBackupPolicy, ColumnDef, DeletePolicy, EntityMetadata, FieldMetadata,
    IndexDef, IndexDirection, IndexMetadata, IndexMethod, IndexPredicateDef,
    RelationChangePropagation, RelationKeyVisibility, RelationMetadata, SearchBackendStrategy,
    SearchFieldDef, SearchIndexDef, SearchIndexStrategy, SearchJsonPathDef, SearchRelationFieldDef,
    SearchWeight, SpatialColumnDef, SpatialGeometryType, SpatialKind,
};

pub use migration_types::{
    AppliedMigrationRecord, AppliedMigrationReport, AppliedSchemaUpgrade, ApplyOptions,
    MigrationApplicationMetadata, MigrationPlan, MigrationRisk, MigrationStep,
    OpaqueIndexReplacements, PlanOptions, PlannedMigration, PlannedMigrationStep,
    PlannedSchemaUpgrade, SchemaDiagnostic, SchemaDiagnosticKind, SchemaDiagnosticSeverity,
    SchemaDiff, SchemaPolicy, SchemaValidationReport,
};
pub(super) use migration_types::{PlanSettings, SqliteRetentionContext};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use mutation_context::MutationContext;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) use mutation_context::PostCommit;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) use mutation_context::WriteEnd;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
pub(super) use mutation_context::WriteTransaction;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use mutation_context::{__WriteAcknowledgementScope, WriteTracker};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use mutation_ops::{
    MutationContextBoundedDeleteWhere, MutationContextBoundedUpdateWhere,
    MutationContextCompareAndSwap, MutationContextDeleteById, MutationContextDeleteByKey,
    MutationContextDeleteWhere, MutationContextFindById, MutationContextFindByKey,
    MutationContextInsert, MutationContextInsertIfAbsent, MutationContextKeysetConnectionPage,
    MutationContextKeysetPage, MutationContextPredicateUpdate, MutationContextUpdateById,
    MutationContextUpdateByKey, MutationContextUpdateWhere, MutationContextUpsert, MutationHook,
    RetentionPurge,
};

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use mutation_query::{MutationQuery, WriteInputContext, WriteQuery};

pub use mutation_types::{
    BoundedMutationOutcome, ConditionalUpdateOutcome, EntityState, InsertIfAbsentOutcome,
    MutationEvent, MutationFieldValue, MutationLimit, MutationPhase, PredicateUpdateOutcome,
    ReadSnapshotError, RetentionPurgeEvent, RetentionPurgeOutcome, TransactionCommitOutcome,
    TransactionError, TransactionMode, UpsertOutcome, WriteOrigin,
};

pub use policies::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, FieldPolicy, NotificationError,
    PostCommitErrorHandler, RelationReadScope, RowPolicy, ScopeEntityPolicy, ScopeRequirement,
};
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use policies::{PostImageReader, WriteInputTransform};

pub use relation_transition::RelationTransition;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) use relation_transition::{CommitReceipt, RelationTransitionParts, Supersession};

pub(crate) use policy_handle::PolicyView;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub use policy_handle::TransactionPolicyHandle;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) use policy_handle::ensure_transaction_entity_write_access;

pub(super) use schema_model::generated_index_name;
pub use schema_model::{
    CheckConstraintDef, CheckConstraintModel, ColumnModel, ForeignKeyColumnPairModel,
    ForeignKeyModel, PlannedSchemaTarget, RlsEntityMetadata, RlsOperation, RlsOperationPolicy,
    RlsPolicyPlan, RlsSchemaModel, SchemaModel, SchemaTarget, SchemaTargetValidationReport,
    SearchFieldModel, SearchIndexModel, SearchJsonPathModel, SearchRelationFieldModel, TableModel,
};

pub(crate) use schema_snapshot::fnv1a64;
pub use schema_snapshot::{
    ColumnBackupDescriptor, EntityBackupDescriptor, EntityDependencyDescriptor,
    GraphqlOrmSchemaSnapshot, PlannedSchemaStage, SchemaAbi, SchemaStage,
    backup_descriptors_from_entities, schema_snapshot_from_entities, stable_rls_schema_hash,
    stable_schema_hash, stable_schema_model_hash,
};
pub(super) use schema_snapshot::{
    find_invalid_relation_metadata, validate_static_entity_relations,
};

pub(crate) use sql_value::encode_hex_lower;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(crate) use sql_value::push_hex_lower;
#[cfg(feature = "_mssql")]
pub(crate) use sql_value::{MssqlParameterType, MssqlTemporalType, TemporalParameter};
#[doc(hidden)]
pub use sql_value::{MssqlTypedValue, binary_key_id, composite_key_id};
pub use sql_value::{SqlValue, TemporalKind, TemporalValue};

pub(crate) use transient_input::TRANSIENT_INPUT_INVALID;
#[doc(hidden)]
pub use transient_input::{__refuse_transient_variable_defaults, BoundedTransientInput};
pub use transient_input::{
    CreateAcknowledge, CreateReceipt, PRINCIPAL_KEY_BINDING_REFUSAL, PrincipalKeyBinding,
    transient_input_argument,
};

/// Resolve a principal-bound key for a generated resolver, failing closed.
#[doc(hidden)]
pub fn __bind_principal_key<K: PrincipalKeyBinding>(
    ctx: &async_graphql::Context<'_>,
) -> async_graphql::Result<K::Key> {
    // The host's error is dropped whole: no message, code or extension of it
    // reaches the client or a diagnostic under any compatibility setting.
    K::bind(ctx).map_err(|_| {
        crate::graphql::errors::OrmPublicError::with_message(
            crate::graphql::errors::OrmErrorCode::Forbidden,
            PRINCIPAL_KEY_BINDING_REFUSAL,
        )
        .into_graphql_error()
    })
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'tx, B> MutationContext<'tx, B>
where
    B: WriteBackend,
{
    /// [`Self::run_mutation_hook`] for a generated write: the hook dispatch
    /// step of the write pipeline (`write_pipeline`).
    ///
    /// **Macro-internal.** Host code uses [`Self::run_mutation_hook`].
    ///
    /// `request` is the originating GraphQL request and the authority its
    /// admission issued; a repository write passes `None`.
    ///
    /// A request is refused, before the hook runs, unless its authority was
    /// earned for `entity` under this request and field, on this
    /// transaction's `Database`, and is issued in this transaction for the
    /// row `id` and an event that reports `action`; a create must be
    /// dispatched in the transaction its invocation's root admission began.
    /// Each row dispatches each phase once.
    ///
    /// On a database that propagates request authority to hooks, the hook's
    /// operations on this transaction then present that request when it is
    /// still admitted to write the entity on the `GraphqlMutation` surface:
    /// the entity decision is asked again here. A nested invocation keeps the
    /// authority already presented.
    ///
    /// A [`GeneratedWriteAuthority`](super::GeneratedWriteAuthority) has no
    /// public constructor, and this dispatcher is crate-private (`pub(crate)`):
    /// only runtime write-pipeline and repository helpers inside `graphql-orm`
    /// invoke it, so host crates cannot attach originating-request authority
    /// outside the pipeline.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn __run_generated_write_hook(
        &mut self,
        entity: &super::GeneratedWriteEntity,
        request: Option<super::__GeneratedWriteRequestAuthority<'_, '_>>,
        phase: MutationPhase,
        action: ChangeAction,
        id: String,
        changes: Vec<MutationFieldValue>,
        before_state: Option<EntityState>,
        after_state: Option<EntityState>,
    ) -> async_graphql::Result<()> {
        if let Some((ctx, admitted)) = request {
            admitted.__require_dispatch(
                entity,
                ctx,
                self.db,
                self.identity,
                self.write_invocation.as_ref(),
                &phase,
                action,
                &id,
                &changes,
            )?;
        }
        let metadata = entity.metadata();
        let policies = entity.field_policies();
        let event = MutationEvent {
            phase,
            action,
            entity_name: entity.entity_name(),
            table_name: entity.table_name(),
            metadata,
            id,
            changes,
            before_state,
            after_state,
        };
        let ctx = request.map(|(ctx, _)| ctx);
        let presented = self
            .hook_request
            .as_ref()
            .is_some_and(|request| request.is_live());
        let authority = match request {
            Some((ctx, _))
                if self.db.propagates_request_authority_to_hooks()
                    && !presented
                    && self.db.mutation_hook().is_some()
                    && matches!(
                        self.db
                            .can_access_entity(
                                Some(ctx),
                                event.entity_name,
                                event.metadata.write_policy,
                                EntityAccessKind::Write,
                                EntityAccessSurface::GraphqlMutation,
                            )
                            .await,
                        Ok(true)
                    ) =>
            {
                Some(std::sync::Arc::new(
                    crate::graphql::auth::HookRequestAuthority::capture(ctx),
                ))
            }
            _ => None,
        };
        self.dispatch_mutation_hook(ctx, &event, Some(policies), authority)
            .await
    }
}

/// Narrow transaction-bound capability for regulated retention maintenance.
///
/// Values of this type can only be created by
/// [`Database::retention_transaction`](crate::db::Database::retention_transaction)
/// or its auth-aware counterpart. It intentionally exposes append/query
/// operations and generated bounded purge, but no raw executor or ordinary
/// update/delete surface.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub struct RetentionContext<'tx, B: WriteBackend = DefaultWriteBackend> {
    mutation: MutationContext<'tx, B>,
    poisoned: bool,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
impl<'tx, B> RetentionContext<'tx, B>
where
    B: super::TransactionBackend,
{
    /// Purge a nonempty typed match set from an explicitly retention-enabled
    /// append-only entity, subject to an explicit nonzero maximum.
    ///
    /// # Errors
    ///
    /// Returns an ORM error if the entity or row policy denies access, the
    /// predicate is empty or cannot be rendered entirely by the database,
    /// trigger context or hooks fail, or selected and affected cardinality do
    /// not match exactly. Any error poisons the context so it cannot be caught
    /// and followed by a successful commit.
    pub async fn purge<T>(
        &mut self,
        filter: <T as RetentionPurge<B>>::Filter,
        limit: MutationLimit,
    ) -> crate::Result<RetentionPurgeOutcome>
    where
        T: RetentionPurge<B>,
    {
        let result = self.purge_inner::<T>(filter, limit).await;
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }
}
