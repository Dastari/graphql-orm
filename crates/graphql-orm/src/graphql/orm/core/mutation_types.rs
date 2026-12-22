use super::super::query::ChangeAction;
use super::metadata::EntityMetadata;
use super::sql_value::SqlValue;
use std::any::Any;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
/// When a mutation hook runs relative to the write it describes.
///
/// Both phases run inside the write transaction, before commit.
pub enum MutationPhase {
    /// Before the write statement runs. The event has no after state.
    Before,
    /// After the write statement ran and the written row passed the row write policy, but
    /// before commit. A hook error here rolls the transaction back.
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Where a write came from, as seen by a [`WriteInputTransform`](super::WriteInputTransform).
///
/// The origin is set by the ORM, never by a client.
pub enum WriteOrigin {
    /// A generated GraphQL mutation.
    GraphqlMutation,
    /// A Rust repository or transaction call.
    Repository,
    /// A generated write executed while a mutation hook is running.
    InternalMutationHook,
}

/// Isolation intent for an ORM-managed transaction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TransactionMode {
    /// Backend default isolation, suitable when decisions do not race writers.
    #[default]
    Default,
    /// Serialize state-machine decisions against concurrent writers.
    ///
    /// This uses serializable isolation on PostgreSQL and SQL Server and
    /// eagerly acquires the SQLite write lock before the callback can perform
    /// its first read.
    StateMachine,
    /// Run policy-aware reads against a pinned, read-only snapshot.
    ReadSnapshot,
}

impl TransactionMode {
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn require_write(self) -> crate::Result<()> {
        super::super::ensure_sql_write_allowed()?;
        if self == Self::ReadSnapshot {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                super::super::read_snapshot::write_refusal(),
            ));
        }
        Ok(())
    }
}

/// Safe classification of an ORM-managed transaction failure.
#[derive(Clone, Debug)]
pub enum TransactionError {
    /// The callback rejected the operation. The transaction was rolled back.
    Rejected(crate::graphql::errors::OrmPublicError),
    /// The whole callback may be retried from the beginning.
    Retryable(crate::graphql::errors::OrmPublicError),
    /// A non-retryable database or commit failure.
    Failed(crate::graphql::errors::OrmPublicError),
}

/// A read snapshot could not start or complete.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ReadSnapshotError {
    /// The backend has no implementation of read snapshot transactions.
    UnsupportedBackend,
    /// SQLite needs WAL to let other connections commit while the reader runs.
    SqliteWalRequired,
    /// SQLite requires normal locking to let other connections write.
    SqliteNormalLockingRequired,
    /// SQL Server must have `ALLOW_SNAPSHOT_ISOLATION` fully enabled.
    MssqlSnapshotIsolationRequired,
    /// The current task already has a managed transaction.
    NestedTransaction,
    /// The callback attempted an ORM write, even if it caught the refusal.
    WriteRefused,
    /// A callback, driver, transaction-local authorization, or transaction close failure.
    Transaction(TransactionError),
}

impl ReadSnapshotError {
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn into_transaction_error(self) -> TransactionError {
        use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
        if let Self::Transaction(error) = self {
            return error;
        }
        let code = if matches!(self, Self::WriteRefused) {
            OrmErrorCode::Forbidden
        } else {
            OrmErrorCode::Conflict
        };
        TransactionError::Rejected(
            OrmPublicError::with_message(code, self.to_string()).with_read_snapshot_error(self),
        )
    }
}

impl std::fmt::Display for ReadSnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::UnsupportedBackend => {
                "read snapshot transactions are unsupported by this backend"
            }
            Self::SqliteWalRequired => "SQLite read snapshot transactions require WAL journal mode",
            Self::SqliteNormalLockingRequired => {
                "SQLite read snapshot transactions require normal locking mode"
            }
            Self::MssqlSnapshotIsolationRequired => {
                "SQL Server read snapshot transactions require ALLOW_SNAPSHOT_ISOLATION ON"
            }
            Self::NestedTransaction => "nested ORM transactions are not supported",
            Self::WriteRefused => "writes are forbidden inside a read snapshot transaction",
            Self::Transaction(error) => return error.fmt(formatter),
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ReadSnapshotError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transaction(error) => Some(error),
            _ => None,
        }
    }
}

/// Result of a single-statement typed conditional update.
#[derive(Clone, Debug, PartialEq)]
pub enum ConditionalUpdateOutcome<T> {
    /// No row with the supplied primary key exists (or is visible).
    NotFound,
    /// The row exists but one or more expected predicates did not match.
    Conflict,
    /// Exactly one row was updated and returned.
    Updated(T),
}

/// Result of an atomic key-plus-typed-predicate update.
#[derive(Clone, Debug, PartialEq)]
pub enum PredicateUpdateOutcome<T> {
    /// No row with the complete key exists or is visible.
    NotFound,
    /// The key exists, but the additional typed predicate did not match.
    PredicateConflict,
    /// Exactly one row was updated and returned.
    Updated(T),
}

/// Result of an insert that uses a declared primary/unique conflict target.
#[derive(Clone, Debug, PartialEq)]
pub enum InsertIfAbsentOutcome<T> {
    /// The row was inserted by this operation.
    Inserted(T),
    /// A row with the declared conflict target was already present.
    AlreadyPresent(T),
}

/// Explicit upper bound for one typed bulk mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MutationLimit(u32);

impl MutationLimit {
    /// Construct a non-zero affected-row ceiling.
    pub fn new(maximum: u32) -> Result<Self, crate::graphql::errors::OrmPublicError> {
        if maximum == 0 {
            return Err(crate::graphql::errors::OrmPublicError::new(
                crate::graphql::errors::OrmErrorCode::InvalidInput,
            )
            .with_internal("bulk mutation maximum must be greater than zero"));
        }
        Ok(Self(maximum))
    }

    /// The ceiling, as a non-zero row count.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Outcome of a bounded typed bulk mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundedMutationOutcome {
    /// The mutation completed without crossing its explicit ceiling. `affected` is the
    /// exact number of rows it changed.
    Applied {
        /// The exact number of rows the mutation changed.
        affected: u32,
    },
    /// More rows matched than the caller authorized; no rows were changed. `maximum` is the
    /// ceiling that was exceeded.
    LimitExceeded {
        /// The ceiling that was exceeded.
        maximum: u32,
    },
}

/// Outcome of one bounded append-only retention purge.
///
/// A limit overflow is detected before any row is deleted. The surrounding
/// retention transaction remains usable so the host may record or report the
/// rejected maintenance attempt explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetentionPurgeOutcome {
    /// Every matching row was deleted. `affected` is the exact number of rows removed.
    Purged {
        /// The exact number of rows removed.
        affected: u32,
    },
    /// More rows matched than the caller-authorized ceiling; nothing changed. `maximum` is the
    /// ceiling that was exceeded.
    LimitExceeded {
        /// The ceiling that was exceeded.
        maximum: u32,
    },
}

/// Redacted post-commit notification for one successful bounded purge.
///
/// Row contents and predicate values are intentionally absent. Hosts that
/// require durable audit evidence should append their own managed audit entity
/// inside the same retention transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPurgeEvent {
    /// Rust entity type name from managed metadata.
    pub entity_name: &'static str,
    /// Managed physical table name from generated metadata.
    pub table_name: &'static str,
    /// Exact number of rows deleted by the committed purge.
    pub affected: u32,
}

/// Conservative commit outcome; unknown outcomes must not be blindly retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionCommitOutcome {
    /// The runner confirmed rollback or rejected before transaction entry.
    RolledBack,
    /// Commit or rollback completion is not established by this error variant.
    Unknown,
}

impl TransactionError {
    /// Whether rollback is established; preserves the existing error variants.
    ///
    /// This follows the variant alone. After a lost SQL Server connection, a
    /// rejected callback still reports `RolledBack` without the server's
    /// confirmation. `Database::transaction_with_outcome` checks for that.
    pub const fn commit_outcome(&self) -> TransactionCommitOutcome {
        match self {
            Self::Rejected(_) => TransactionCommitOutcome::RolledBack,
            Self::Retryable(_) | Self::Failed(_) => TransactionCommitOutcome::Unknown,
        }
    }

    /// The specific prerequisite or write refusal from a read snapshot, if any.
    pub fn read_snapshot_error(&self) -> Option<&ReadSnapshotError> {
        self.public_error().read_snapshot_error()
    }

    /// The safe public error inside any variant.
    pub fn public_error(&self) -> &crate::graphql::errors::OrmPublicError {
        match self {
            Self::Rejected(error) | Self::Retryable(error) | Self::Failed(error) => error,
        }
    }

    /// Whether the whole callback may be retried from the beginning: `true` only for
    /// [`Retryable`](Self::Retryable).
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Retryable(_))
    }
}

impl std::fmt::Display for TransactionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.public_error().fmt(formatter)
    }
}

impl std::error::Error for TransactionError {}

#[derive(Clone, Debug, PartialEq)]
/// One column value that a mutation sets, as reported to mutation hooks.
///
/// Generated code builds these through the entity-aware helper, which removes internal
/// sort-key shadow columns and replaces sensitive values with `"[redacted]"`.
pub struct MutationFieldValue {
    /// The column name.
    pub field: String,
    /// The bound value, or `"[redacted]"` for a sensitive field.
    pub value: SqlValue,
}

#[derive(Clone, Debug, PartialEq)]
/// The result of an upsert.
pub struct UpsertOutcome<T> {
    /// Whether the upsert created or updated the row.
    pub action: ChangeAction,
    /// The row as it exists after the upsert.
    pub entity: T,
}

#[derive(Clone)]
/// A snapshot of an entity row handed to mutation hooks.
///
/// It holds the typed row and its JSON form. For an entity with sensitive fields the JSON
/// view is redacted, but whether [`downcast_ref`](Self::downcast_ref) exposes the typed row
/// depends on how the state was captured: ordinary entities keep the full typed row, while
/// repository-only entities with sensitive fields keep only the redacted JSON object.
pub struct EntityState {
    pub(super) value: Arc<dyn Any + Send + Sync>,
    pub(super) json: serde_json::Value,
}

impl EntityState {
    /// Borrow the captured value as `T`, or `None` when it has a different type.
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.value.downcast_ref::<T>()
    }

    /// The JSON form of the row, with sensitive fields redacted where the entity declares any.
    pub fn as_json(&self) -> &serde_json::Value {
        &self.json
    }
}

#[derive(Clone)]
/// What a mutation hook is told about one write.
///
/// The same event shape is delivered in both [`MutationPhase`]s.
pub struct MutationEvent {
    /// Whether the hook runs before or after the write statement.
    pub phase: MutationPhase,
    /// Whether the write creates, updates or deletes the row.
    pub action: ChangeAction,
    /// The Rust entity type name.
    pub entity_name: &'static str,
    /// The physical table name.
    pub table_name: &'static str,
    /// Generated metadata for the entity.
    pub metadata: &'static EntityMetadata,
    /// The identifier of the affected row, as generated code renders its primary key.
    ///
    /// For creates on an entity with `#[graphql_orm(auto_generated = "mssql_identity")]`,
    /// this field is empty (`""`, never a fake `"0"`) during [`MutationPhase::Before`]
    /// because SQL Server has not assigned the `IDENTITY` value yet, and holds the
    /// actual server-assigned key during [`MutationPhase::After`].
    pub id: String,
    /// The columns the write sets. Sensitive values are redacted and sort-key shadow columns
    /// are omitted.
    pub changes: Vec<MutationFieldValue>,
    /// The row before the write: `None` for a create.
    pub before_state: Option<EntityState>,
    /// The row after the write: `None` before the write runs and for a delete.
    pub after_state: Option<EntityState>,
}

impl MutationEvent {
    /// The before state as `T`, or `Ok(None)` when there is none.
    ///
    /// # Errors
    ///
    /// Fails when the state holds a different type, for example the redacted JSON object kept for
    /// a repository-only entity with sensitive fields.
    pub fn before<T: 'static>(&self) -> async_graphql::Result<Option<&T>> {
        self.before_state
            .as_ref()
            .map(|state| {
                state.downcast_ref::<T>().ok_or_else(|| {
                    async_graphql::Error::new(format!(
                        "Mutation before_state for {} is not {}",
                        self.entity_name,
                        std::any::type_name::<T>()
                    ))
                })
            })
            .transpose()
    }

    /// The after state as `T`, or `Ok(None)` when there is none.
    ///
    /// # Errors
    ///
    /// Fails when the state holds a different type, for example the redacted JSON object kept for
    /// a repository-only entity with sensitive fields.
    pub fn after<T: 'static>(&self) -> async_graphql::Result<Option<&T>> {
        self.after_state
            .as_ref()
            .map(|state| {
                state.downcast_ref::<T>().ok_or_else(|| {
                    async_graphql::Error::new(format!(
                        "Mutation after_state for {} is not {}",
                        self.entity_name,
                        std::any::type_name::<T>()
                    ))
                })
            })
            .transpose()
    }
}
