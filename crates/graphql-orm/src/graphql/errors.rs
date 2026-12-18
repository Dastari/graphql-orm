//! Stable public ORM error codes for GraphQL and repository surfaces.
//!
//! Internal database, migration, filesystem, and configuration details stay on
//! the server side. GraphQL clients receive only a stable code and a safe
//! message unless an application deliberately maps additional extensions.

use async_graphql::ErrorExtensions;
use std::fmt;

/// Stable public error codes exposed to GraphQL clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrmErrorCode {
    /// Client input failed validation.
    InvalidInput,
    /// No authenticated principal was present.
    Unauthenticated,
    /// The principal is authenticated but not authorized.
    Forbidden,
    /// The requested resource was not found or is not visible.
    NotFound,
    /// The operation conflicts with current state.
    Conflict,
    /// A database constraint was violated without leaking schema names.
    ConstraintViolation,
    /// A pagination cursor was malformed, corrupted, bound to another query,
    /// or version-mismatched. Static cursors are not authenticated.
    CursorInvalid,
    /// A requested page size exceeded the configured maximum.
    PageLimitExceeded,
    /// A temporary dependency failure occurred.
    ServiceUnavailable,
    /// An unexpected internal error occurred.
    InternalError,
    /// Authorization policy configuration is incomplete under strict mode.
    AuthorizationMisconfigured,
}

impl OrmErrorCode {
    /// Wire representation used in GraphQL `extensions.code`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "INVALID_INPUT",
            Self::Unauthenticated => "UNAUTHENTICATED",
            Self::Forbidden => "FORBIDDEN",
            Self::NotFound => "NOT_FOUND",
            Self::Conflict => "CONFLICT",
            Self::ConstraintViolation => "CONSTRAINT_VIOLATION",
            Self::CursorInvalid => "CURSOR_INVALID",
            Self::PageLimitExceeded => "PAGE_LIMIT_EXCEEDED",
            Self::ServiceUnavailable => "SERVICE_UNAVAILABLE",
            Self::InternalError => "INTERNAL_ERROR",
            Self::AuthorizationMisconfigured => "AUTHORIZATION_MISCONFIGURED",
        }
    }

    /// Safe default public message for this code.
    pub const fn default_message(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid input",
            Self::Unauthenticated => "unauthenticated",
            Self::Forbidden => "forbidden",
            Self::NotFound => "not found",
            Self::Conflict => "conflict",
            Self::ConstraintViolation => "constraint violation",
            Self::CursorInvalid => "invalid cursor",
            Self::PageLimitExceeded => "page limit exceeded",
            Self::ServiceUnavailable => "service unavailable",
            Self::InternalError => "internal error",
            Self::AuthorizationMisconfigured => "authorization is misconfigured",
        }
    }
}

impl fmt::Display for OrmErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a mutation's write did, as the error's `extensions.outcome` reports it.
///
/// Generated mutation roots send it on every error once a host enables
/// [`DatabaseBuilder::mutation_error_outcome`](crate::db::DatabaseBuilder::mutation_error_outcome).
/// Runtime GraphQL mutations send `committed` and `unknown` from the same
/// vocabulary. A client must read an absent value as [`Self::Unknown`].
/// The outcome says whether the write took effect, never whether a retry
/// would succeed; the error's `code` says that.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MutationOutcome {
    /// The write committed. Repeating the mutation applies it again.
    Committed,
    /// Refused before the mutation attempted its write, for example by
    /// authentication, an entity or row policy, or a before hook. Nothing
    /// was written.
    Refused,
    /// The write was attempted and rolled back, for example after a failed
    /// statement or an after hook's refusal. Nothing remains.
    Failed,
    /// The server cannot tell, for example because the commit itself failed.
    Unknown,
}

impl MutationOutcome {
    /// Wire representation used in GraphQL `extensions.outcome`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Committed => "committed",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    /// Whether the server proved that nothing was written.
    pub const fn wrote_nothing(self) -> bool {
        matches!(self, Self::Refused | Self::Failed)
    }
}

impl fmt::Display for MutationOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why an internal error happened, as a fixed, non-sensitive class.
///
/// Every `graphql_orm::internal_error` event carries it as the `cause` field,
/// whether or not `GRAPHQL_ORM_LOG_INTERNAL_ERRORS` is set. It is derived from
/// the error's type and code only: it never holds driver text, SQL, schema
/// names or values. Clients never see it. Read an unknown class as
/// [`Self::Other`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum InternalErrorCause {
    /// The database refused to wait longer for a lock another transaction
    /// held: SQLite `SQLITE_BUSY` or `SQLITE_LOCKED` after `busy_timeout`,
    /// PostgreSQL `lock_not_available` (55P03) or SQL Server lock request
    /// timeout (1222).
    LockTimeout,
    /// The database aborted the transaction to resolve a conflict with
    /// another one: a serialization failure or a deadlock.
    TransactionConflict,
    /// No pooled connection became free within the pool's acquire timeout.
    PoolTimeout,
    /// The connection pool was closed.
    PoolClosed,
    /// Any other database or driver failure.
    Driver,
    /// A host callback (mutation hook, policy, input transform) failed
    /// without a public code.
    Callback,
    /// An internal failure of another kind.
    Other,
}

impl InternalErrorCause {
    /// Wire representation used in the `cause` event field.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LockTimeout => "lock_timeout",
            Self::TransactionConflict => "transaction_conflict",
            Self::PoolTimeout => "pool_timeout",
            Self::PoolClosed => "pool_closed",
            Self::Driver => "driver",
            Self::Callback => "callback",
            Self::Other => "other",
        }
    }

    /// Classify a database or pool error by its type and code alone.
    pub fn of_sqlx(error: &sqlx::Error) -> Self {
        match error {
            // A carried public error without a class is not a driver failure.
            sqlx::Error::Decode(inner) => match inner.downcast_ref::<PublicErrorCarrier>() {
                Some(carrier) => carrier.0.cause.unwrap_or(Self::Other),
                None => Self::Driver,
            },
            sqlx::Error::PoolTimedOut => Self::PoolTimeout,
            sqlx::Error::PoolClosed => Self::PoolClosed,
            _ => mssql_cause(error)
                .or_else(|| {
                    let code = error.as_database_error()?.code()?;
                    match code.as_ref() {
                        // SQLite busy and locked, primary and extended codes.
                        "5" | "6" | "261" | "262" | "517" => Some(Self::LockTimeout),
                        // PostgreSQL `lock_not_available`.
                        "55P03" => Some(Self::LockTimeout),
                        // PostgreSQL serialization failure and deadlock.
                        "40001" | "40P01" => Some(Self::TransactionConflict),
                        _ => None,
                    }
                })
                .unwrap_or(Self::Driver),
        }
    }
}

impl fmt::Display for InternalErrorCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Progress of one generated mutation root, for its `extensions.outcome`.
///
/// Generated code marks the write and the commit; the root's error then
/// reports the last phase reached. It starts refused, and only moves forward.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct MutationOutcomeTracker(std::sync::Arc<std::sync::atomic::AtomicU8>);

impl MutationOutcomeTracker {
    const REFUSED: u8 = 0;
    const FAILED: u8 = 1;
    const UNKNOWN: u8 = 2;
    const COMMITTED: u8 = 3;

    pub fn new() -> Self {
        Self::default()
    }

    fn advance(&self, phase: u8) {
        self.0
            .fetch_max(phase, std::sync::atomic::Ordering::Relaxed);
    }

    /// The mutation is about to run its write statement.
    pub fn write_attempted(&self) {
        self.advance(Self::FAILED);
    }

    /// The commit is about to be sent; from here the server may not know.
    pub fn commit_started(&self) {
        self.advance(Self::UNKNOWN);
    }

    /// The commit returned success.
    pub fn committed(&self) {
        self.advance(Self::COMMITTED);
    }

    /// A principal-bound ownership refusal: the transaction can no longer
    /// commit, so nothing was written, and every such refusal reports the
    /// same outcome whichever statement it followed.
    pub fn __ownership_refused(&self) {
        self.0
            .store(Self::REFUSED, std::sync::atomic::Ordering::Relaxed);
    }

    /// The outcome an error raised now would report.
    pub fn outcome(&self) -> MutationOutcome {
        match self.0.load(std::sync::atomic::Ordering::Relaxed) {
            Self::REFUSED => MutationOutcome::Refused,
            Self::FAILED => MutationOutcome::Failed,
            Self::COMMITTED => MutationOutcome::Committed,
            _ => MutationOutcome::Unknown,
        }
    }

    /// Whether the request's database has opted into `extensions.outcome`.
    ///
    /// A schema whose backend serves several root sets has no request-wide
    /// database; use [`Self::enabled_for`] there.
    pub fn enabled<B: crate::graphql::orm::OrmBackend>(ctx: &async_graphql::Context<'_>) -> bool {
        crate::db::request_database_opt::<B>(ctx)
            .is_some_and(crate::db::Database::mutation_error_outcome_enabled)
    }

    /// Whether the database of entity `E` has opted into `extensions.outcome`.
    pub fn enabled_for<E: 'static, B: crate::graphql::orm::OrmBackend>(
        ctx: &async_graphql::Context<'_>,
    ) -> bool {
        crate::db::request_entity_database_opt::<E, B>(ctx)
            .is_some_and(crate::db::Database::mutation_error_outcome_enabled)
    }

    /// Stamp the root's error with its outcome, under the host's opt-in.
    ///
    /// The ORM's value replaces any `outcome` a host callback set, so a
    /// callback cannot report a committed write as refused.
    pub fn finish<T, B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &async_graphql::Context<'_>,
        result: async_graphql::Result<T>,
    ) -> async_graphql::Result<T> {
        result.map_err(|mut error| {
            if Self::enabled::<B>(ctx) {
                error
                    .extensions
                    .get_or_insert_with(Default::default)
                    .set("outcome", self.outcome().as_str());
            }
            error
        })
    }

    /// [`Self::finish`] under the opt-in of entity `E`'s database.
    #[doc(hidden)]
    pub fn finish_for<E: 'static, T, B: crate::graphql::orm::OrmBackend>(
        &self,
        ctx: &async_graphql::Context<'_>,
        result: async_graphql::Result<T>,
    ) -> async_graphql::Result<T> {
        result.map_err(|mut error| {
            if Self::enabled_for::<E, B>(ctx) {
                error
                    .extensions
                    .get_or_insert_with(Default::default)
                    .set("outcome", self.outcome().as_str());
            }
            error
        })
    }
}

/// Request data opting generated SQLite mutation fields into no-wait writer admission.
///
/// Add with `async_graphql::Request::data(SqliteMutationNoWait)`. Each field tries
/// separately, after entity admission and before transaction hooks. This does not
/// bound policy work, statements or commit. A spare pool slot may take up to
/// 100 ms to open. See [the checkout and cancellation rules](crate::db::Database::try_state_machine_transaction).
/// Other backends and standalone repository writes are unaffected.
#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, Debug, Default)]
pub struct SqliteMutationNoWait;

/// A generated SQLite field could not start its write transaction.
/// No transaction hook ran. Earlier admission work and sibling fields may have
/// had effects. Only retry a single isolated field with fresh, repeatable admission.
#[cfg(feature = "sqlite")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqliteMutationContention {
    /// No connection was available within the checkout budget.
    Pool,
    /// SQLite refused the immediate writer lock.
    Writer,
}

// Keep the source private. An application refusal can use the same public code
// and extensions without having failed at this particular transaction boundary.
#[cfg(feature = "sqlite")]
struct PreWriteContention(SqliteMutationContention);

#[cfg(feature = "sqlite")]
impl SqliteMutationContention {
    /// Recognize an ORM refusal in the original in-process execution response.
    /// Serialized errors, ordinary busy errors and callback failures carry no proof.
    pub fn from_error(error: &async_graphql::ServerError) -> Option<Self> {
        error.source::<PreWriteContention>().map(|source| source.0)
    }

    pub(crate) fn is_refusal(error: &async_graphql::Error) -> bool {
        error
            .source
            .as_ref()
            .is_some_and(|s| s.is::<PreWriteContention>())
    }

    pub(crate) fn refusal(self, error: sqlx::Error) -> sqlx::Error {
        let mut public = OrmPublicError::from_sqlx(&error);
        public.detail = Some(Box::new(ErrorDetail::Contention(self)));
        sqlx_error_from_public(public)
    }
}

/// Public-facing ORM error with an optional internal diagnostic source.
#[derive(Clone)]
pub struct OrmPublicError {
    /// Stable public code.
    pub code: OrmErrorCode,
    /// Safe client-visible message.
    pub message: String,
    /// Optional correlation / audit id.
    pub correlation_id: Option<String>,
    /// Internal diagnostic text never exposed by default GraphQL extensions.
    pub(crate) internal: Option<String>,
    pub(crate) retryable: bool,
    denied_write_field: Option<Box<str>>,
    // An authored refusal's own message and extensions, rendered only at the
    // GraphQL boundary. Not the whole `async_graphql::Error`, whose type-erased
    // source would make this public type lose its auto traits.
    detail: Option<Box<ErrorDetail>>,
    pub(crate) runtime_mutation_code: Option<&'static str>,
    cause: Option<InternalErrorCause>,
    commit_outcome: Option<MutationOutcome>,
}

#[derive(Clone)]
enum ErrorDetail {
    Application(ApplicationRefusal),
    #[cfg(feature = "sqlite")]
    Contention(SqliteMutationContention),
    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    ReadSnapshot(super::orm::ReadSnapshotError),
}

#[derive(Clone)]
struct ApplicationRefusal {
    message: String,
    extensions: Option<async_graphql::ErrorExtensionValues>,
}

impl fmt::Debug for OrmPublicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OrmPublicError")
            .field("code", &self.code)
            .field("message", &self.message)
            .field("correlation_id", &self.correlation_id)
            .field("internal", &self.internal.as_ref().map(|_| "[redacted]"))
            .field("retryable", &self.retryable)
            .field("cause", &self.cause)
            .finish()
    }
}

impl fmt::Display for OrmPublicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for OrmPublicError {}

impl From<sqlx::Error> for OrmPublicError {
    fn from(error: sqlx::Error) -> Self {
        Self::from_sqlx(&error)
    }
}

impl OrmPublicError {
    /// Create a public error with the default safe message for `code`.
    pub fn new(code: OrmErrorCode) -> Self {
        Self {
            code,
            message: code.default_message().to_string(),
            correlation_id: None,
            internal: None,
            retryable: false,
            runtime_mutation_code: None,
            denied_write_field: None,
            detail: None,
            cause: None,
            commit_outcome: None,
        }
    }

    /// Create a public error with an explicit safe message.
    pub fn with_message(code: OrmErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            correlation_id: None,
            internal: None,
            retryable: false,
            runtime_mutation_code: None,
            denied_write_field: None,
            detail: None,
            cause: None,
            commit_outcome: None,
        }
    }

    #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
    pub(crate) fn with_read_snapshot_error(mut self, error: super::orm::ReadSnapshotError) -> Self {
        self.detail = Some(Box::new(ErrorDetail::ReadSnapshot(error)));
        self
    }

    pub(crate) fn read_snapshot_error(&self) -> Option<&super::orm::ReadSnapshotError> {
        match self.detail.as_deref() {
            #[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
            Some(ErrorDetail::ReadSnapshot(error)) => Some(error),
            _ => None,
        }
    }

    /// Attach an internal diagnostic string for server-side tracing only.
    pub fn with_internal(mut self, internal: impl Into<String>) -> Self {
        self.internal = Some(internal.into());
        self
    }

    /// Attach a correlation id that may be returned to clients.
    pub fn with_correlation_id(mut self, correlation_id: impl Into<String>) -> Self {
        self.correlation_id = Some(correlation_id.into());
        self
    }

    /// Safe runtime mutation code retained through the transaction runner, when applicable.
    pub fn runtime_mutation_code(&self) -> Option<&'static str> {
        self.runtime_mutation_code
    }

    /// Whether retrying the complete transaction is safe and recommended.
    ///
    /// Always `false` after a failed commit of
    /// [`Database::transaction`](crate::db::Database::transaction) or
    /// [`Database::retention_transaction`](crate::db::Database::retention_transaction):
    /// the server may have kept the write, so the outcome is unknown, even
    /// when the transaction error is
    /// [`TransactionError::Retryable`](crate::graphql::orm::TransactionError::Retryable).
    pub const fn is_retryable(&self) -> bool {
        self.retryable
    }

    /// The non-sensitive class of an internal failure, when the ORM
    /// classified one. It is logged as the `cause` field of the
    /// `graphql_orm::internal_error` event and never sent to clients.
    pub const fn cause(&self) -> Option<InternalErrorCause> {
        self.cause
    }

    pub(crate) fn with_cause(mut self, cause: InternalErrorCause) -> Self {
        self.cause = Some(cause);
        self
    }

    /// Mark the error as safe to retry as a whole transaction.
    pub(crate) fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    /// Record what a failed commit left behind, for the internal-error event.
    ///
    /// An unknown outcome is never safe to retry: the server may have kept
    /// the write, so retrying could run non-idempotent work twice.
    pub(crate) fn with_commit_outcome(mut self, outcome: MutationOutcome) -> Self {
        if outcome == MutationOutcome::Unknown {
            self.retryable = false;
        }
        self.commit_outcome = Some(outcome);
        self
    }

    #[cfg(test)]
    pub(crate) const fn commit_outcome(&self) -> Option<MutationOutcome> {
        self.commit_outcome
    }

    /// Convenience constructors.
    pub fn unauthenticated() -> Self {
        Self::new(OrmErrorCode::Unauthenticated)
    }

    /// Forbidden decision with the default message.
    pub fn forbidden() -> Self {
        Self::new(OrmErrorCode::Forbidden)
    }

    /// Forbidden write naming only the public GraphQL field that was refused.
    pub fn field_write_denied(field: &str) -> Self {
        let mut error = Self::with_message(
            OrmErrorCode::Forbidden,
            format!("write denied for field {field}"),
        );
        error.denied_write_field = Some(field.into());
        error
    }

    /// Not-found decision that does not reveal cross-tenant existence.
    pub fn not_found() -> Self {
        Self::new(OrmErrorCode::NotFound)
    }

    /// Internal failure that hides infrastructure details from clients.
    pub fn internal(internal: impl Into<String>) -> Self {
        Self::new(OrmErrorCode::InternalError).with_internal(internal)
    }

    /// Map a backend SQL error into a public error without leaking SQL text.
    pub fn from_sqlx(error: &sqlx::Error) -> Self {
        if let sqlx::Error::Decode(error) = error
            && let Some(carrier) = error.downcast_ref::<PublicErrorCarrier>()
        {
            return carrier.0.clone();
        }
        // SQL Server error numbers share the text space of SQLite result
        // codes and SQLSTATEs (262 is a permission error there), so a SQL
        // Server error is classified by its own type only.
        let mssql = mssql_server_error(error);
        let retryable = match mssql {
            Some(retryable) => retryable,
            None => error
                .as_database_error()
                .and_then(|error| error.code())
                .is_some_and(|code| {
                    matches!(
                        code.as_ref(),
                        "5" | "6" | "261" | "262" | "517" | "40001" | "40P01" | "55P03"
                    )
                }),
        };
        let cause = Some(InternalErrorCause::of_sqlx(error));
        if retryable {
            return Self {
                retryable: true,
                cause,
                ..Self::new(OrmErrorCode::ServiceUnavailable).with_internal(error.to_string())
            };
        }
        let mut public = match error {
            sqlx::Error::RowNotFound => Self::not_found(),
            // PostgreSQL `insufficient_privilege`: a row-level security
            // `WITH CHECK` refusal or a missing privilege.
            sqlx::Error::Database(db)
                if mssql.is_none() && db.code().as_deref() == Some("42501") =>
            {
                Self::new(OrmErrorCode::Forbidden).with_internal(error.to_string())
            }
            sqlx::Error::Database(db)
                if db.is_unique_violation()
                    || db.is_foreign_key_violation()
                    || db.is_check_violation()
                    || is_sqlite_restrict_foreign_key_refusal(db.as_ref()) =>
            {
                Self::new(OrmErrorCode::ConstraintViolation).with_internal(error.to_string())
            }
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                Self::new(OrmErrorCode::ServiceUnavailable).with_internal(error.to_string())
            }
            other => Self::internal(other.to_string()),
        };
        if public.internal.is_some() {
            public.cause = cause;
        }
        public
    }

    /// Classify a host policy callback failure where no authored text may
    /// reach a caller unless the callback marked it as a public refusal.
    ///
    /// A refusal with an ORM public `code` extension other than
    /// `INTERNAL_ERROR`, or a typed [`OrmPublicError`] propagated with `?`,
    /// keeps its code and message. Every other failure, including a plain
    /// `async_graphql::Error::new(text)` without a code, reads as
    /// `INTERNAL_ERROR` with the default message on every surface; its text is
    /// kept as a server-side diagnostic only.
    pub(crate) fn from_callback(error: async_graphql::Error) -> Self {
        let mut public = Self::from(sqlx_error_from_graphql(error));
        if public.code == OrmErrorCode::InternalError
            && matches!(public.detail.as_deref(), Some(ErrorDetail::Application(_)))
        {
            // The general classifier lets the GraphQL boundary render an
            // uncoded authored message as written. These callbacks get no
            // such allowance: only a known public code marks text as safe.
            public.detail = None;
        }
        public
    }

    /// Convert into a GraphQL error, preserving explicit application callback extensions.
    /// Infrastructure failures expose only safe ORM extensions.
    pub fn into_graphql_error(mut self) -> async_graphql::Error {
        #[cfg(feature = "sqlite")]
        let contention = match self.detail.as_deref() {
            Some(ErrorDetail::Contention(reason)) => Some(*reason),
            _ => None,
        };
        if let Some(ErrorDetail::Application(refusal)) = self.detail.take().map(|detail| *detail) {
            if let Some(internal) = &self.internal {
                tracing_log_internal(&self, internal);
            }
            let mut error = async_graphql::Error::new(refusal.message);
            error.extensions = refusal.extensions;
            return error;
        }
        let mut error = async_graphql::Error::new(self.message.clone());
        error = error.extend_with(|_, extensions| {
            extensions.set("code", self.code.as_str());
            if let Some(field) = &self.denied_write_field {
                extensions.set("deniedWriteField", field.to_string());
            }
            if let Some(correlation_id) = &self.correlation_id {
                extensions.set("correlationId", correlation_id.clone());
            }
        });
        #[cfg(feature = "sqlite")]
        if let Some(reason) = contention {
            error.source = Some(std::sync::Arc::new(PreWriteContention(reason)));
            error.extensions.get_or_insert_with(Default::default).set(
                "sqliteMutationContention",
                match reason {
                    SqliteMutationContention::Pool => "pool",
                    SqliteMutationContention::Writer => "writer",
                },
            );
        }
        // Keep internal diagnostics on the server-side Debug path only.
        if let Some(internal) = &self.internal {
            tracing_log_internal(&self, internal);
        }
        error
    }
}

/// `Some(retryable)` when `error` is an error SQL Server reported.
#[cfg(feature = "_mssql")]
fn mssql_server_error(error: &sqlx::Error) -> Option<bool> {
    error
        .as_database_error()
        .and_then(|error| error.try_downcast_ref::<crate::db::mssql::MssqlServerError>())
        .map(crate::db::mssql::MssqlServerError::is_retryable)
}

#[cfg(not(feature = "_mssql"))]
fn mssql_server_error(_error: &sqlx::Error) -> Option<bool> {
    None
}

/// The cause class of an error SQL Server reported, by its error number.
#[cfg(feature = "_mssql")]
fn mssql_cause(error: &sqlx::Error) -> Option<InternalErrorCause> {
    let number = error
        .as_database_error()?
        .try_downcast_ref::<crate::db::mssql::MssqlServerError>()?
        .number();
    Some(match number {
        // Lock request time out period exceeded.
        1222 => InternalErrorCause::LockTimeout,
        // Deadlock victim, snapshot update conflict, memory-optimized
        // table conflicts.
        1205 | 3960 | 41301 | 41302 | 41305 | 41325 | 41839 => {
            InternalErrorCause::TransactionConflict
        }
        _ => InternalErrorCause::Driver,
    })
}

#[cfg(not(feature = "_mssql"))]
fn mssql_cause(_error: &sqlx::Error) -> Option<InternalErrorCause> {
    None
}

/// Recognize a delete or key update refused by an SQLite `ON DELETE/UPDATE RESTRICT` action.
///
/// SQLite implements `RESTRICT` as an internal trigger program that raises
/// `RAISE(ABORT, 'FOREIGN KEY constraint failed')`, so the failure carries the
/// extended code `SQLITE_CONSTRAINT_TRIGGER` (1811) rather than
/// `SQLITE_CONSTRAINT_FOREIGNKEY` (787), and sqlx reports it as
/// `ErrorKind::Other`. The rule requires both structured signals available:
/// the SQLite driver error type with extended code 1811, and SQLite's exact
/// foreign-key message. Any other trigger failure, including an application
/// `RAISE(ABORT, ...)` with a different message, remains unclassified. An
/// application trigger that raises the identical foreign-key message is, by
/// construction, indistinguishable and is treated as a foreign-key refusal.
#[cfg(feature = "sqlite")]
fn is_sqlite_restrict_foreign_key_refusal(error: &dyn sqlx::error::DatabaseError) -> bool {
    /// SQLite extended result code `SQLITE_CONSTRAINT_TRIGGER`.
    const SQLITE_CONSTRAINT_TRIGGER: &str = "1811";
    /// The fixed message SQLite's foreign-key engine raises for a `RESTRICT` action.
    const SQLITE_FOREIGN_KEY_MESSAGE: &str = "FOREIGN KEY constraint failed";
    error
        .try_downcast_ref::<sqlx::sqlite::SqliteError>()
        .is_some()
        && error.code().as_deref() == Some(SQLITE_CONSTRAINT_TRIGGER)
        && error.message() == SQLITE_FOREIGN_KEY_MESSAGE
}

#[cfg(not(feature = "sqlite"))]
fn is_sqlite_restrict_foreign_key_refusal(_: &dyn sqlx::error::DatabaseError) -> bool {
    false
}

// Private type identity is the trust boundary: SQL/driver strings cannot create it.
// It travels as `Decode`, not `Io`, because consumers commonly treat `Io` as a
// transient connection failure and retry it, and a refusal must never be retried.
struct PublicErrorCarrier(OrmPublicError);
impl fmt::Debug for PublicErrorCarrier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PublicErrorCarrier([redacted])")
    }
}
impl fmt::Display for PublicErrorCarrier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Hosts commonly turn a repository error into a GraphQL message with
        // `to_string()`, so this text may reach clients. It carries only the
        // code's default message and the stable code: never authored text or
        // the transport token.
        let code = self.0.code;
        write!(f, "{} ({})", code.default_message(), code.as_str())
    }
}
impl std::error::Error for PublicErrorCarrier {}

/// Preserve a trusted public error through generated SQLx-result paths.
/// The private typed carrier cannot be constructed by database or driver text.
#[doc(hidden)]
pub fn sqlx_error_from_public(error: OrmPublicError) -> sqlx::Error {
    sqlx::Error::Decode(Box::new(PublicErrorCarrier(error)))
}

fn public_error_transport(error: OrmPublicError) -> String {
    if let Some(internal) = &error.internal {
        tracing_log_internal(&error, internal);
    }
    if let Some(field) = &error.denied_write_field {
        return format!("graphql-orm-public:FIELD_WRITE_DENIED:{field}");
    }
    format!("graphql-orm-public:{}", error.code.as_str())
}

pub(crate) fn public_code(code: &str) -> Option<OrmErrorCode> {
    match code {
        "INVALID_INPUT" => Some(OrmErrorCode::InvalidInput),
        "UNAUTHENTICATED" => Some(OrmErrorCode::Unauthenticated),
        "FORBIDDEN" => Some(OrmErrorCode::Forbidden),
        "NOT_FOUND" => Some(OrmErrorCode::NotFound),
        "CONFLICT" => Some(OrmErrorCode::Conflict),
        "CONSTRAINT_VIOLATION" => Some(OrmErrorCode::ConstraintViolation),
        "CURSOR_INVALID" => Some(OrmErrorCode::CursorInvalid),
        "PAGE_LIMIT_EXCEEDED" => Some(OrmErrorCode::PageLimitExceeded),
        "SERVICE_UNAVAILABLE" => Some(OrmErrorCode::ServiceUnavailable),
        "AUTHORIZATION_MISCONFIGURED" => Some(OrmErrorCode::AuthorizationMisconfigured),
        "INTERNAL_ERROR" => Some(OrmErrorCode::InternalError),
        _ => None,
    }
}

fn public_error_from_loader_transport(message: &str) -> OrmPublicError {
    if let Some(field) = message.strip_prefix("graphql-orm-public:FIELD_WRITE_DENIED:") {
        return OrmPublicError::field_write_denied(field);
    }
    let code = message
        .strip_prefix("graphql-orm-public:")
        .and_then(public_code)
        .unwrap_or(OrmErrorCode::InternalError);
    OrmPublicError::new(code)
}

/// Preserve only the safe public category through a generated loader's String error.
/// Internal diagnostics follow the same server-only path as GraphQL errors.
#[doc(hidden)]
pub fn loader_error_from_sqlx(error: sqlx::Error) -> String {
    public_error_transport(OrmPublicError::from(error))
}

/// Decode a generated loader's safe category, sanitizing unknown host failures.
#[doc(hidden)]
pub fn graphql_error_from_loader(error: String) -> async_graphql::Error {
    if error.starts_with("graphql-orm-public:") {
        public_error_from_loader_transport(&error).into_graphql_error()
    } else {
        graphql_internal_error(error)
    }
}

/// Preserve an application callback's explicit message and extensions through SQLx.
/// Only call this at a trusted GraphQL callback boundary; never with driver text.
///
/// A callback's code and message are kept when it carries an allow-listed ORM
/// public `code` extension, or is a typed [`OrmPublicError`] propagated with `?`,
/// on both repository and GraphQL surfaces. `INTERNAL_ERROR`, by either route,
/// always has the default message.
///
/// An error with no `code` extension is not a deliberate public refusal: it
/// reads as `INTERNAL_ERROR` with the default message on every surface, and
/// its text is kept as a server-side diagnostic, unless the schema serving
/// the request opted in with [`UncodedCallbackMessages`]. An error with an
/// application-defined code reads as `INTERNAL_ERROR` with the default
/// message for repository callers, while
/// [`OrmPublicError::into_graphql_error`] renders it as the callback wrote it.
#[doc(hidden)]
pub fn sqlx_error_from_graphql(error: async_graphql::Error) -> sqlx::Error {
    classify_callback_error(
        error,
        EXPOSING_UNCODED_CALLBACK_MESSAGES
            .try_with(|expose| *expose)
            .unwrap_or(false),
    )
}

// The opt-in belongs to one schema. Its extension carries it for the
// request or subscription it serves; scopes restore on exit and are never
// shared between schemas or concurrent tasks. Work outside the scope, such
// as a task the host spawns, keeps the default.
tokio::task_local! { static EXPOSING_UNCODED_CALLBACK_MESSAGES: bool; }

/// Let the text of an uncoded host callback error reach the clients of one
/// GraphQL schema.
///
/// By default an error that an entity policy, row policy, write-input
/// transform or mutation hook returns with a plain message and no `code`
/// extension (for example `async_graphql::Error::new(text)`) is reported to
/// clients as `INTERNAL_ERROR` with the default message, and the text is only
/// logged. A deliberate refusal carries a public code, for example
/// `OrmPublicError::with_message(OrmErrorCode::Forbidden, text)`, and always
/// keeps its code and message.
///
/// `UncodedCallbackMessages(true)`, installed on a schema, restores the
/// earlier contract for the queries, mutations and subscriptions that schema
/// executes: generated GraphQL operations and [`graphql_error_from_sqlx`]
/// render an uncoded error as the callback wrote it. Generated
/// `schema_builder`s install it from
/// [`Database::exposes_uncoded_callback_messages`](crate::db::Database::exposes_uncoded_callback_messages),
/// so set the opt-in on the `Database` the schema serves, with
/// [`DatabaseBuilder::expose_uncoded_callback_messages`](crate::db::DatabaseBuilder::expose_uncoded_callback_messages)
/// or [`Database::with_uncoded_callback_messages_exposed`](crate::db::Database::with_uncoded_callback_messages_exposed).
/// Another schema in the same process is unaffected. A handwritten schema
/// installs the extension itself. Opt in only when every callback's uncoded
/// text is safe for that schema's clients. Repository callers reading
/// `OrmPublicError::message` see the default message either way.
#[derive(Clone, Copy, Debug, Default)]
pub struct UncodedCallbackMessages(pub bool);

impl async_graphql::extensions::ExtensionFactory for UncodedCallbackMessages {
    fn create(&self) -> std::sync::Arc<dyn async_graphql::extensions::Extension> {
        std::sync::Arc::new(*self)
    }
}

#[async_graphql::async_trait::async_trait]
impl async_graphql::extensions::Extension for UncodedCallbackMessages {
    async fn execute(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        operation_name: Option<&str>,
        next: async_graphql::extensions::NextExecute<'_>,
    ) -> async_graphql::Response {
        EXPOSING_UNCODED_CALLBACK_MESSAGES
            .scope(self.0, next.run(ctx, operation_name))
            .await
    }

    fn subscribe<'s>(
        &self,
        ctx: &async_graphql::extensions::ExtensionContext<'_>,
        stream: futures::stream::BoxStream<'s, async_graphql::Response>,
        next: async_graphql::extensions::NextSubscribe<'_>,
    ) -> futures::stream::BoxStream<'s, async_graphql::Response> {
        let expose = self.0;
        let mut inner = next.run(ctx, stream);
        Box::pin(futures::stream::poll_fn(move |cx| {
            EXPOSING_UNCODED_CALLBACK_MESSAGES
                .sync_scope(expose, || futures::Stream::poll_next(inner.as_mut(), cx))
        }))
    }
}

fn classify_callback_error(error: async_graphql::Error, expose_uncoded: bool) -> sqlx::Error {
    let category = error
        .extensions
        .as_ref()
        .and_then(|ext| ext.get("code"))
        .and_then(|value| match value {
            async_graphql::Value::String(code) => Some(code.as_str()),
            _ => None,
        });
    // `?` in a callback converts through `From<T: Display>`, which records a source and
    // takes the failure's own text as the message. That is not an authored refusal,
    // unless the source is itself a typed public error the host constructed.
    if error.source.is_some() && category.is_none() {
        let source = error.source.as_ref();
        if let Some(public) = source.and_then(|source| source.downcast_ref::<OrmPublicError>()) {
            let mut public = public.clone();
            if public.code == OrmErrorCode::InternalError {
                // As for a code extension, `INTERNAL_ERROR` never marks its text as safe.
                let message = std::mem::replace(
                    &mut public.message,
                    OrmErrorCode::InternalError.default_message().to_string(),
                );
                if public.internal.is_none() {
                    public.internal = Some(message);
                }
                public.cause.get_or_insert(InternalErrorCause::Callback);
            }
            return sqlx_error_from_public(public);
        }
        // A database error the callback hit keeps its own class.
        return sqlx_error_from_public(
            source
                .and_then(|source| source.downcast_ref::<sqlx::Error>())
                .map(OrmPublicError::from_sqlx)
                .unwrap_or_else(|| {
                    OrmPublicError::internal(error.message.clone())
                        .with_cause(InternalErrorCause::Callback)
                }),
        );
    }
    let known = category.and_then(public_code);
    let code = known.unwrap_or(OrmErrorCode::InternalError);
    let mut public = OrmPublicError::new(code);
    if code == OrmErrorCode::InternalError {
        // Only an allow-listed public code marks the message as safe for
        // repository callers; any other message stays a server-side diagnostic.
        public.internal = Some(error.message.clone());
        public.cause = Some(InternalErrorCause::Callback);
        if known.is_some() {
            // An explicit `INTERNAL_ERROR` is internal on every surface.
            return sqlx_error_from_public(public);
        }
        if category.is_none() && !expose_uncoded {
            // No code at all: not a deliberate public refusal. Its text stays
            // a server-side diagnostic unless the host opted in.
            return sqlx_error_from_public(public);
        }
    } else {
        public.message = error.message.clone();
    }
    // The GraphQL boundary renders a coded refusal as written.
    public.detail = Some(Box::new(ErrorDetail::Application(ApplicationRefusal {
        message: error.message,
        extensions: error.extensions,
    })));
    sqlx_error_from_public(public)
}

/// Apply the bulk callback refusal classifier at a GraphQL callback boundary.
///
/// Failures without a string `code` extension receive a safe ORM category and
/// the default message, unless the schema opted in with
/// [`UncodedCallbackMessages`]. Coded refusals retain their message
/// and all extensions. Internal
/// diagnostics use the same opt-in server reporting path as repository failures.
#[doc(hidden)]
pub fn graphql_error_from_callback(error: impl Into<async_graphql::Error>) -> async_graphql::Error {
    graphql_error_from_sqlx(sqlx_error_from_graphql(error.into()))
}

/// Map a repository/SQL error into a GraphQL error with safe public fields.
pub fn graphql_error_from_sqlx(error: sqlx::Error) -> async_graphql::Error {
    OrmPublicError::from_sqlx(&error).into_graphql_error()
}

/// Map any displayable internal failure into a safe GraphQL internal error.
pub fn graphql_internal_error(error: impl fmt::Display) -> async_graphql::Error {
    OrmPublicError::internal(error.to_string()).into_graphql_error()
}

/// Report an internal diagnostic through `tracing`.
///
/// Every report is an event on the `graphql_orm::internal_error` target that
/// carries the public code, the non-sensitive [`InternalErrorCause`] as
/// `cause`, and `retryable`; a failed commit also carries `outcome`. Failures
/// (`INTERNAL_ERROR`, `SERVICE_UNAVAILABLE` and `AUTHORIZATION_MISCONFIGURED`)
/// are `ERROR` events and refusals are `DEBUG` events. Those fields are fixed
/// strings and booleans derived from error types and codes. The diagnostic
/// text can quote driver or host callback messages, so it is attached as the
/// `detail` field only when the operator has set
/// `GRAPHQL_ORM_LOG_INTERNAL_ERRORS`. The ORM never formats a row or a bound
/// value into it.
fn tracing_log_internal(error: &OrmPublicError, internal: &str) {
    let detail = std::env::var_os("GRAPHQL_ORM_LOG_INTERNAL_ERRORS").map(|_| internal);
    let code = error.code.as_str();
    let cause = error.cause.unwrap_or(InternalErrorCause::Other).as_str();
    let retryable = error.retryable;
    let outcome = error.commit_outcome.map(MutationOutcome::as_str);
    if matches!(
        code,
        "INTERNAL_ERROR" | "SERVICE_UNAVAILABLE" | "AUTHORIZATION_MISCONFIGURED"
    ) {
        tracing::error!(
            target: "graphql_orm::internal_error",
            code,
            cause,
            retryable,
            outcome,
            detail,
            "graphql-orm internal error"
        );
    } else {
        tracing::debug!(
            target: "graphql_orm::internal_error",
            code,
            cause,
            retryable,
            outcome,
            detail,
            "graphql-orm refusal"
        );
    }
}

/// The field errors a running request has buffered, guarded against a
/// poisoned buffer.
///
/// async-graphql collects a request's field errors behind a standard mutex.
/// Generated resolvers read its length and cut it back so that a withheld
/// row or event releases none of the diagnostics its host callbacks
/// buffered. A panic while the buffer is locked poisons it. The helpers here
/// then drop everything it holds, so no private diagnostic outlives the
/// failure, clear the poison, and report a typed `INTERNAL_ERROR` instead of
/// panicking in the request path. Clearing the poison matters: async-graphql
/// locks the same buffer when it builds the response and would panic there.
#[doc(hidden)]
pub mod buffered_errors {
    use super::OrmPublicError;
    use std::sync::Mutex;

    fn poisoned() -> async_graphql::Error {
        OrmPublicError::internal("the request's error buffer was poisoned by a panic")
            .into_graphql_error()
    }

    pub(crate) fn count_in<E>(errors: &Mutex<Vec<E>>) -> async_graphql::Result<usize> {
        match errors.lock() {
            Ok(errors) => Ok(errors.len()),
            Err(recovered) => {
                recover(errors, recovered);
                Err(poisoned())
            }
        }
    }

    /// Empty a poisoned buffer and clear its poison. The request goes on to
    /// build its response, which locks the buffer again and would panic on a
    /// poisoned one; the typed error is what reports the failure.
    fn recover<E>(
        errors: &Mutex<Vec<E>>,
        recovered: std::sync::PoisonError<std::sync::MutexGuard<'_, Vec<E>>>,
    ) {
        recovered.into_inner().clear();
        errors.clear_poison();
    }

    pub(crate) fn truncate_in<E>(errors: &Mutex<Vec<E>>, keep: usize) -> async_graphql::Result<()> {
        match errors.lock() {
            Ok(mut errors) => {
                errors.truncate(keep);
                Ok(())
            }
            Err(recovered) => {
                recover(errors, recovered);
                Err(poisoned())
            }
        }
    }

    /// How many field errors the request has buffered so far.
    ///
    /// # Errors
    ///
    /// `INTERNAL_ERROR` when the buffer is poisoned; it is emptied first.
    pub fn count(ctx: &async_graphql::Context<'_>) -> async_graphql::Result<usize> {
        count_in(&ctx.query_env.errors)
    }

    /// Drop every field error buffered after the first `keep`.
    ///
    /// # Errors
    ///
    /// `INTERNAL_ERROR` when the buffer is poisoned; it is emptied first.
    pub fn truncate(ctx: &async_graphql::Context<'_>, keep: usize) -> async_graphql::Result<()> {
        truncate_in(&ctx.query_env.errors, keep)
    }

    /// Drop every buffered field error, also from a poisoned buffer, whose
    /// poison is cleared. For a path that is already ending with its own
    /// error.
    pub fn clear(ctx: &async_graphql::Context<'_>) {
        let _ = truncate(ctx, 0);
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Arc;

        fn code(error: async_graphql::Error) -> Option<String> {
            error
                .extensions
                .and_then(|extensions| match extensions.get("code") {
                    Some(async_graphql::Value::String(code)) => Some(code.clone()),
                    _ => None,
                })
        }

        fn poison<E: Send + 'static>(errors: &Arc<Mutex<Vec<E>>>) {
            let held = errors.clone();
            let panicked = std::thread::spawn(move || {
                let _guard = held.lock().unwrap();
                panic!("poison the buffer");
            })
            .join();
            assert!(panicked.is_err() && errors.is_poisoned());
        }

        /// A buffer poisoned by a panic is refused with a typed error, not a
        /// second panic. It keeps none of its diagnostics and is usable
        /// again, so the request can still build its response (#511).
        #[test]
        fn a_poisoned_buffer_is_a_typed_error_emptied_and_usable_again() {
            let errors = Arc::new(Mutex::new(vec!["private diagnostic"]));
            assert_eq!(count_in(&errors).unwrap(), 1);
            poison(&errors);
            assert_eq!(
                code(count_in(&errors).unwrap_err()).as_deref(),
                Some("INTERNAL_ERROR")
            );
            assert!(!errors.is_poisoned());
            assert!(errors.lock().unwrap().is_empty());
            errors.lock().unwrap().push("later diagnostic");
            poison(&errors);
            let refused = truncate_in(&errors, 1).unwrap_err();
            assert_eq!(refused.message, "internal error");
            assert_eq!(code(refused).as_deref(), Some("INTERNAL_ERROR"));
            assert!(!errors.is_poisoned());
            assert!(errors.lock().unwrap().is_empty());
        }

        #[test]
        fn a_healthy_buffer_is_counted_and_cut_back() {
            let errors = Mutex::new(vec![1, 2, 3]);
            assert_eq!(count_in(&errors).unwrap(), 3);
            truncate_in(&errors, 1).unwrap();
            assert_eq!(*errors.lock().unwrap(), [1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carried_refusals_read_as_their_code_and_never_as_a_connection_failure() {
        let error = sqlx_error_from_public(OrmPublicError::new(
            OrmErrorCode::AuthorizationMisconfigured,
        ));
        assert!(!matches!(error, sqlx::Error::Io(_)));
        assert!(error.to_string().contains("AUTHORIZATION_MISCONFIGURED"));
        assert!(!error.to_string().contains("graphql-orm-public"));
        let refusal = async_graphql::Error::new("private application detail")
            .extend_with(|_, ext| ext.set("code", "FORBIDDEN"));
        let error = sqlx_error_from_graphql(refusal);
        assert!(!error.to_string().contains("private application detail"));
        assert!(!format!("{error:?}").contains("private application detail"));
    }

    #[test]
    fn converted_callback_failures_stay_masked_but_authored_refusals_do_not() {
        // `?` inside a callback converts through `From<T: Display>`, so the message is
        // the failure's own text, which can hold SQL or driver detail.
        let text = "SELECT secret FROM private_table";
        for converted in [
            async_graphql::Error::from(sqlx::Error::Protocol(text.into())),
            async_graphql::Error::from(std::io::Error::other(text)),
        ] {
            let error = graphql_error_from_sqlx(sqlx_error_from_graphql(converted));
            assert_eq!(error.message, "internal error");
            assert_eq!(
                error.extensions.unwrap().get("code"),
                Some(&async_graphql::Value::from("INTERNAL_ERROR"))
            );
        }
        // #682: an uncoded error is not a public refusal unless the host opts in.
        let plain = graphql_error_from_sqlx(classify_callback_error(
            async_graphql::Error::new("uncoded refusal"),
            false,
        ));
        assert_eq!(plain.message, "internal error");
        assert_eq!(
            plain.extensions.unwrap().get("code"),
            Some(&async_graphql::Value::from("INTERNAL_ERROR"))
        );
        let exposed = graphql_error_from_sqlx(classify_callback_error(
            async_graphql::Error::new("uncoded refusal"),
            true,
        ));
        assert_eq!(exposed.message, "uncoded refusal");
        // A refusal with a public code keeps its code and message either way.
        let public = graphql_error_from_sqlx(classify_callback_error(
            OrmPublicError::with_message(OrmErrorCode::Forbidden, "not yours").into_graphql_error(),
            false,
        ));
        assert_eq!(public.message, "not yours");
        let coded = async_graphql::Error::from(std::io::Error::other("explicit refusal"))
            .extend_with(|_, ext| ext.set("code", "CUSTOM_REFUSAL"));
        let coded = graphql_error_from_sqlx(sqlx_error_from_graphql(coded));
        assert_eq!(coded.message, "explicit refusal");
    }

    #[test]
    fn callback_sources_mean_the_graphql_field_even_for_leaf_errors() {
        // A leaf error has no nested std::error::Error source; From still stores it.
        let leaf = std::io::Error::other("private leaf diagnostic");
        assert!(std::error::Error::source(&leaf).is_none());
        let converted = async_graphql::Error::from(leaf);
        assert!(converted.source.is_some());
        let public = OrmPublicError::from(sqlx_error_from_graphql(converted));
        assert_eq!(public.code, OrmErrorCode::InternalError);
        assert_eq!(public.internal.as_deref(), Some("private leaf diagnostic"));

        struct HostRefusal;
        impl From<HostRefusal> for async_graphql::Error {
            fn from(_: HostRefusal) -> Self {
                Self::new("host refusal").extend_with(|_, ext| {
                    ext.set("code", "HOST_REFUSAL");
                    ext.set("detail", "preserved");
                })
            }
        }
        let converted: async_graphql::Result<()> = (|| {
            Err(HostRefusal)?;
            Ok(())
        })();
        let converted = converted.unwrap_err();
        assert!(converted.source.is_none());
        let extensions = converted.extensions.clone();
        let public = graphql_error_from_callback(converted);
        assert_eq!(public.message, "host refusal");
        assert_eq!(public.extensions, extensions);

        let sqlx = sqlx_error_from_graphql(async_graphql::Error::from(sqlx::Error::PoolClosed));
        let public = OrmPublicError::from(sqlx);
        assert_eq!(public.code, OrmErrorCode::ServiceUnavailable);
        assert!(public.internal.is_some());
    }

    #[test]
    fn application_refusal_roundtrips_but_prefix_text_is_not_trusted() {
        let error = async_graphql::Error::new("application refusal")
            .extend_with(|_, ext| ext.set("code", "CUSTOM_REFUSAL"));
        let restored = graphql_error_from_sqlx(sqlx_error_from_graphql(error));
        assert_eq!(restored.message, "application refusal");
        assert_eq!(
            restored.extensions.unwrap().get("code"),
            Some(&async_graphql::Value::from("CUSTOM_REFUSAL"))
        );
        for text in [
            "graphql-orm-public:FIELD_WRITE_DENIED:secret",
            "graphql-orm-public:FORBIDDEN",
        ] {
            for source in [
                sqlx::Error::Protocol(text.into()),
                sqlx::Error::Io(std::io::Error::other(text.to_owned())),
                sqlx::Error::Decode(text.into()),
            ] {
                let error = graphql_error_from_sqlx(source);
                assert_eq!(error.message, "internal error");
                assert_eq!(
                    error.extensions.unwrap().get("code"),
                    Some(&async_graphql::Value::from("INTERNAL_ERROR"))
                );
            }
        }
    }

    #[test]
    fn graphql_extensions_are_safe() {
        let error = OrmPublicError::internal("relation \"secret_table\" does not exist")
            .with_correlation_id("corr-1")
            .into_graphql_error();
        assert_eq!(error.message, "internal error");
        let extensions = error.extensions.expect("extensions");
        assert_eq!(
            extensions.get("code").map(|value| value.to_string()),
            Some("\"INTERNAL_ERROR\"".to_string())
        );
        assert_eq!(
            extensions
                .get("correlationId")
                .map(|value| value.to_string()),
            Some("\"corr-1\"".to_string())
        );
        let rendered = format!("{extensions:?}");
        assert!(!rendered.contains("secret_table"));
    }

    #[test]
    fn repository_policy_category_survives_legacy_sqlx_result_without_detail() {
        let sqlx = sqlx_error_from_public(
            OrmPublicError::new(OrmErrorCode::AuthorizationMisconfigured)
                .with_internal("secret policy and table detail"),
        );
        assert!(matches!(sqlx, sqlx::Error::Decode(_)));
        assert!(!sqlx.to_string().contains("secret policy"));
        let public = OrmPublicError::from(sqlx);
        assert_eq!(public.code, OrmErrorCode::AuthorizationMisconfigured);
        assert!(!format!("{public:?}").contains("secret policy"));

        let graphql = OrmPublicError::forbidden().into_graphql_error();
        let public = OrmPublicError::from(sqlx_error_from_graphql(graphql));
        assert_eq!(public.code, OrmErrorCode::Forbidden);
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn sqlite_restrict_refusal_is_a_constraint_violation_but_other_triggers_are_not() {
        use sqlx::Connection;
        let mut conn = sqlx::SqliteConnection::connect("sqlite::memory:")
            .await
            .unwrap();
        for statement in [
            "PRAGMA foreign_keys = ON",
            "CREATE TABLE parent (id TEXT PRIMARY KEY)",
            "CREATE TABLE restricted (id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id) ON DELETE RESTRICT)",
            "CREATE TABLE no_action (id TEXT PRIMARY KEY, parent TEXT REFERENCES parent(id))",
            "CREATE TABLE guarded (id TEXT PRIMARY KEY)",
            "CREATE TRIGGER guarded_abort BEFORE DELETE ON guarded BEGIN SELECT RAISE(ABORT, 'guarded rows are immutable'); END",
            "INSERT INTO parent (id) VALUES ('r'), ('n')",
            "INSERT INTO restricted (id, parent) VALUES ('c', 'r')",
            "INSERT INTO no_action (id, parent) VALUES ('c', 'n')",
            "INSERT INTO guarded (id) VALUES ('g')",
        ] {
            sqlx::query(statement).execute(&mut conn).await.unwrap();
        }
        let classify = |error: sqlx::Error| {
            let code = error
                .as_database_error()
                .and_then(|db| db.code().map(|code| code.into_owned()));
            (code, OrmPublicError::from_sqlx(&error).code)
        };

        let restrict = sqlx::query("DELETE FROM parent WHERE id = 'r' RETURNING id")
            .fetch_all(&mut conn)
            .await
            .err()
            .expect("RESTRICT refusal");
        assert_eq!(
            classify(restrict),
            (Some("1811".into()), OrmErrorCode::ConstraintViolation)
        );

        let no_action = sqlx::query("DELETE FROM parent WHERE id = 'n'")
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert_eq!(
            classify(no_action),
            (Some("787".into()), OrmErrorCode::ConstraintViolation)
        );

        let trigger = sqlx::query("DELETE FROM guarded WHERE id = 'g'")
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert_eq!(
            classify(trigger),
            (Some("1811".into()), OrmErrorCode::InternalError)
        );

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM parent")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(count, 2);
    }

    /// A database error that reports only a code, like a driver would.
    #[derive(Debug)]
    struct CodedError(&'static str);

    impl fmt::Display for CodedError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "relation private_table: SELECT secret ({})", self.0)
        }
    }

    impl std::error::Error for CodedError {}

    impl sqlx::error::DatabaseError for CodedError {
        fn message(&self) -> &str {
            "relation private_table: SELECT secret"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(self.0.into())
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    /// #1622: the logged cause is derived from the error's type and code.
    #[test]
    fn causes_classify_lock_conflict_pool_driver_and_callback_failures() {
        let coded = |code| sqlx::Error::Database(Box::new(CodedError(code)));
        for (code, cause) in [
            ("5", InternalErrorCause::LockTimeout),
            ("6", InternalErrorCause::LockTimeout),
            ("261", InternalErrorCause::LockTimeout),
            ("262", InternalErrorCause::LockTimeout),
            ("517", InternalErrorCause::LockTimeout),
            ("55P03", InternalErrorCause::LockTimeout),
            ("40001", InternalErrorCause::TransactionConflict),
            ("40P01", InternalErrorCause::TransactionConflict),
            ("42P01", InternalErrorCause::Driver),
            ("1", InternalErrorCause::Driver),
        ] {
            let public = OrmPublicError::from_sqlx(&coded(code));
            assert_eq!(public.cause(), Some(cause), "{code}");
            assert_eq!(InternalErrorCause::of_sqlx(&coded(code)), cause, "{code}");
        }
        assert_eq!(
            OrmPublicError::from_sqlx(&sqlx::Error::PoolTimedOut).cause(),
            Some(InternalErrorCause::PoolTimeout)
        );
        // A refusal carries no internal diagnostic, so no cause.
        assert_eq!(
            OrmPublicError::from_sqlx(&sqlx::Error::RowNotFound).cause(),
            None
        );

        // Host callbacks: uncoded text and typed internal errors are callback
        // failures; a database error the callback returned keeps its class.
        let uncoded = OrmPublicError::from_callback(async_graphql::Error::new("hook text"));
        assert_eq!(uncoded.cause(), Some(InternalErrorCause::Callback));
        let typed =
            OrmPublicError::from_callback(OrmPublicError::internal("typed").into_graphql_error());
        assert_eq!(typed.code, OrmErrorCode::InternalError);
        assert_eq!(typed.cause(), Some(InternalErrorCause::Callback));
        let converted = OrmPublicError::from_callback(async_graphql::Error::from(
            std::io::Error::other("io text"),
        ));
        assert_eq!(converted.cause(), Some(InternalErrorCause::Callback));
        let busy = OrmPublicError::from_callback(async_graphql::Error::from(coded("5")));
        assert_eq!(busy.cause(), Some(InternalErrorCause::LockTimeout));
        assert!(busy.is_retryable());
        // The cause survives the generated-code carrier.
        let carried = OrmPublicError::from(sqlx_error_from_public(busy));
        assert_eq!(carried.cause(), Some(InternalErrorCause::LockTimeout));
        // A coded public refusal is not an internal failure.
        let refusal = OrmPublicError::from_callback(
            OrmPublicError::with_message(OrmErrorCode::Forbidden, "no").into_graphql_error(),
        );
        assert_eq!(refusal.cause(), None);
    }

    /// A carried public error without a classified cause is an internal
    /// failure of another kind, not a driver failure.
    #[test]
    fn a_carried_public_error_without_a_cause_is_other() {
        for public in [
            OrmPublicError::internal("private diagnostic"),
            OrmPublicError::new(OrmErrorCode::Conflict),
            OrmPublicError::forbidden(),
        ] {
            assert_eq!(
                InternalErrorCause::of_sqlx(&sqlx_error_from_public(public)),
                InternalErrorCause::Other
            );
        }
        let classified =
            OrmPublicError::internal("lock").with_cause(InternalErrorCause::LockTimeout);
        assert_eq!(
            InternalErrorCause::of_sqlx(&sqlx_error_from_public(classified)),
            InternalErrorCause::LockTimeout
        );
        // A decode error from the driver is still a driver failure.
        assert_eq!(
            InternalErrorCause::of_sqlx(&sqlx::Error::Decode("bad column".into())),
            InternalErrorCause::Driver
        );
    }

    /// An unknown commit outcome is never reported as safe to retry.
    #[test]
    fn an_unknown_commit_outcome_is_never_retryable() {
        let error = OrmPublicError::new(OrmErrorCode::ServiceUnavailable)
            .with_internal("commit failed")
            .with_cause(InternalErrorCause::LockTimeout)
            .retryable()
            .with_commit_outcome(MutationOutcome::Unknown);
        assert!(!error.is_retryable());
        assert_eq!(error.commit_outcome(), Some(MutationOutcome::Unknown));
        assert_eq!(error.cause(), Some(InternalErrorCause::LockTimeout));
    }

    #[test]
    fn debug_redacts_internal() {
        let error = OrmPublicError::internal("password=super-secret");
        let debug = format!("{error:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("super-secret"));
    }
}
