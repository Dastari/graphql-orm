use super::super::query::ChangeAction;
use super::metadata::EntityMetadata;
use super::sql_value::SqlValue;
use std::any::Any;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub enum MutationPhase {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOrigin {
    GraphqlMutation,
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

    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Outcome of a bounded typed bulk mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoundedMutationOutcome {
    /// The mutation completed without crossing its explicit ceiling.
    Applied { affected: u32 },
    /// More rows matched than the caller authorized; no rows were changed.
    LimitExceeded { maximum: u32 },
}

/// Outcome of one bounded append-only retention purge.
///
/// A limit overflow is detected before any row is deleted. The surrounding
/// retention transaction remains usable so the host may record or report the
/// rejected maintenance attempt explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetentionPurgeOutcome {
    /// Every matching row was deleted and `affected` is exact.
    Purged { affected: u32 },
    /// More rows matched than the caller-authorized ceiling; nothing changed.
    LimitExceeded { maximum: u32 },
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

    pub fn public_error(&self) -> &crate::graphql::errors::OrmPublicError {
        match self {
            Self::Rejected(error) | Self::Retryable(error) | Self::Failed(error) => error,
        }
    }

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
pub struct MutationFieldValue {
    pub field: String,
    pub value: SqlValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UpsertOutcome<T> {
    pub action: ChangeAction,
    pub entity: T,
}

#[derive(Clone)]
pub struct EntityState {
    pub(super) value: Arc<dyn Any + Send + Sync>,
    pub(super) json: serde_json::Value,
}

impl EntityState {
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.value.downcast_ref::<T>()
    }

    pub fn as_json(&self) -> &serde_json::Value {
        &self.json
    }
}

#[derive(Clone)]
pub struct MutationEvent {
    pub phase: MutationPhase,
    pub action: ChangeAction,
    pub entity_name: &'static str,
    pub table_name: &'static str,
    pub metadata: &'static EntityMetadata,
    pub id: String,
    pub changes: Vec<MutationFieldValue>,
    pub before_state: Option<EntityState>,
    pub after_state: Option<EntityState>,
}

impl MutationEvent {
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
