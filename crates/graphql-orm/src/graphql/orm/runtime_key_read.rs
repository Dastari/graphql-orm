//! Checked complete-key reads. Hosts authorize authority, fields and read intent
//! before constructing a request; an owned schema is not an authorization policy.

use super::*;
use std::{error::Error as StdError, fmt};

/// Stable point-read categories, independent of existing exhaustive query enums.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeKeyReadErrorCode {
    /// The key, projection or predicate was built from a different schema (fingerprint)
    /// than the one the request is made on, or key validation reported a schema
    /// mismatch.
    InvalidHandle,
    /// The key does not validate for its collection, for a reason other than a schema
    /// mismatch or a limit.
    InvalidKey,
    /// A predicate belongs to another schema or collection, references a field that is no
    /// longer current, or cannot be used in a key read. SQL Server also refuses string
    /// range predicates (`Lt`, `Lte`, `Gt`, `Gte`, `Between`) with this code.
    InvalidPredicate,
    /// The projection is for another collection or schema, or a projected field does not
    /// resolve.
    InvalidProjection,
    /// The request exceeds its [`RuntimeQueryLimits`]: an empty projection or more
    /// projected fields than allowed, or the key, predicates and binds together exceed
    /// the predicate node, depth or bind-parameter maximum.
    LimitExceeded,
    /// The backend cannot decode runtime rows or run this key read. Plain key reads run
    /// on SQLite and PostgreSQL, locked reads also on SQL Server.
    UnsupportedBackend,
    /// A locking read was requested on SQLite outside [`TransactionMode::StateMachine`].
    InvalidTransactionMode,
    /// More than one row matched the complete key. A missing row, or one hidden by the
    /// required predicate, is a successful `None` instead.
    UnexpectedMultiplicity,
    /// The database or the row decoder failed. The source error is kept for trusted
    /// diagnostics only.
    BackendFailure,
}

impl RuntimeKeyReadErrorCode {
    /// Safe machine-readable category.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidHandle => "invalid_handle",
            Self::InvalidKey => "invalid_key",
            Self::InvalidPredicate => "invalid_predicate",
            Self::InvalidProjection => "invalid_projection",
            Self::LimitExceeded => "limit_exceeded",
            Self::UnsupportedBackend => "unsupported_backend",
            Self::InvalidTransactionMode => "invalid_transaction_mode",
            Self::UnexpectedMultiplicity => "unexpected_multiplicity",
            Self::BackendFailure => "backend_failure",
        }
    }
}

/// Redacted failure. The source chain is for trusted diagnostics only; formatting
/// never includes SQL, backend details, identifiers, key or predicate values.
pub struct RuntimeKeyReadError {
    code: RuntimeKeyReadErrorCode,
    source: Option<Box<dyn StdError + Send + Sync + 'static>>,
}

impl RuntimeKeyReadError {
    fn new(code: RuntimeKeyReadErrorCode) -> Self {
        Self { code, source: None }
    }
    fn with_source(mut self, source: impl StdError + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
    /// Safe category. Missing and policy-hidden rows are both successful `None`.
    pub const fn code(&self) -> RuntimeKeyReadErrorCode {
        self.code
    }
}

impl fmt::Debug for RuntimeKeyReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeKeyReadError")
            .field("code", &self.code)
            .finish_non_exhaustive()
    }
}
impl fmt::Display for RuntimeKeyReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime key read error: {}", self.code.as_str())
    }
}
impl StdError for RuntimeKeyReadError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn StdError + 'static))
    }
}

/// Immutable owned request. Its key retains the validated schema; there is no
/// caller/context borrow, unchecked constructor or deserialization entry.
///
/// Required restriction and optional caller filter obey normal filterability.
/// Identity does not grant public Filter permission. Key columns are returned
/// only if explicitly projected. This low-level API does not invoke static
/// entity/field/row callbacks or establish principal authority.
#[derive(Clone)]
pub struct RuntimeKeyReadRequest {
    key: RuntimeKey,
    projection: RuntimeProjection,
    required_row: RuntimePredicate,
    additional_filter: Option<RuntimePredicate>,
    limits: RuntimeQueryLimits,
}
impl fmt::Debug for RuntimeKeyReadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RuntimeKeyReadRequest([redacted])")
    }
}

fn validate(
    schema: &ValidatedRuntimeSchema,
    key: &RuntimeKey,
    projection: &RuntimeProjection,
    required_row: &RuntimePredicate,
    additional_filter: Option<&RuntimePredicate>,
    limits: RuntimeQueryLimits,
) -> Result<(), RuntimeKeyReadError> {
    use RuntimeKeyReadErrorCode as E;
    if schema.fingerprint() != key.schema().fingerprint() {
        return Err(RuntimeKeyReadError::new(E::InvalidHandle));
    }
    if key.fields().len() > limits.max_bind_parameters {
        return Err(RuntimeKeyReadError::new(E::LimitExceeded));
    }
    key.validate().map_err(|source| {
        let code = match source.code() {
            RuntimeMutationErrorCode::SchemaMismatch => E::InvalidHandle,
            RuntimeMutationErrorCode::LimitExceeded => E::LimitExceeded,
            _ => E::InvalidKey,
        };
        RuntimeKeyReadError::new(code).with_source(source)
    })?;
    if projection.collection() != key.collection()
        || projection.schema_fingerprint() != &schema.fingerprint()
    {
        return Err(RuntimeKeyReadError::new(E::InvalidProjection));
    }
    if projection.fields().is_empty() || projection.fields().len() > limits.max_projection_fields {
        return Err(RuntimeKeyReadError::new(E::LimitExceeded));
    }
    schema
        .resolve_projection(key.collection(), projection.fields())
        .map_err(|source| RuntimeKeyReadError::new(E::InvalidProjection).with_source(source))?;
    // Count the complete conjunction, including internal identity leaves, under
    // this request's limits rather than the limits used to build its handles.
    let mut nodes = key
        .fields()
        .len()
        .checked_add(2)
        .ok_or_else(|| RuntimeKeyReadError::new(E::LimitExceeded))?;
    let mut depth = 3usize; // top conjunction + identity conjunction + equality
    let mut binds = key.fields().len();
    for predicate in std::iter::once(required_row).chain(additional_filter) {
        if !predicate.belongs_to(&schema.fingerprint(), key.collection().id()) {
            return Err(RuntimeKeyReadError::new(E::InvalidPredicate));
        }
        let (predicate_nodes, predicate_depth, predicate_binds) = predicate
            .key_read_budget(limits)
            .ok_or_else(|| RuntimeKeyReadError::new(E::LimitExceeded))?;
        for field in predicate.referenced_fields() {
            let current = schema
                .resolve_field(key.collection(), field.id())
                .map_err(|source| {
                    RuntimeKeyReadError::new(E::InvalidPredicate).with_source(source)
                })?;
            if &current != field {
                return Err(RuntimeKeyReadError::new(E::InvalidPredicate));
            }
        }
        if !predicate.validate_for_key_read(schema, key.collection()) {
            return Err(RuntimeKeyReadError::new(E::InvalidPredicate));
        }
        nodes = nodes
            .checked_add(predicate_nodes)
            .ok_or_else(|| RuntimeKeyReadError::new(E::LimitExceeded))?;
        binds = binds
            .checked_add(predicate_binds)
            .ok_or_else(|| RuntimeKeyReadError::new(E::LimitExceeded))?;
        depth = depth.max(
            predicate_depth
                .checked_add(1)
                .ok_or_else(|| RuntimeKeyReadError::new(E::LimitExceeded))?,
        );
    }
    if nodes > limits.max_predicate_nodes
        || depth > limits.max_predicate_depth
        || binds > limits.max_bind_parameters
    {
        return Err(RuntimeKeyReadError::new(E::LimitExceeded));
    }
    Ok(())
}

impl ValidatedRuntimeSchema {
    /// Construct a checked point read with a mandatory host-required restriction.
    /// Hosts authenticate and authorize the exact fields/intent before this call.
    /// An explicitly constructed true predicate is permitted for trusted hosts;
    /// it does not prove that the host performed authorization.
    ///
    /// Projection/predicate/bind limits include the complete identity conjunction.
    /// Paging/cursor settings are unused: execution always fetches at most two
    /// candidates to detect multiplicity, returning at most one record.
    pub fn runtime_key_read_request(
        &self,
        key: &RuntimeKey,
        projection: &RuntimeProjection,
        required_row: &RuntimePredicate,
        additional_filter: Option<&RuntimePredicate>,
        limits: RuntimeQueryLimits,
    ) -> Result<RuntimeKeyReadRequest, RuntimeKeyReadError> {
        validate(
            self,
            key,
            projection,
            required_row,
            additional_filter,
            limits,
        )?;
        Ok(RuntimeKeyReadRequest {
            key: key.clone(),
            projection: projection.clone(),
            required_row: required_row.clone(),
            additional_filter: additional_filter.cloned(),
            limits,
        })
    }
}

impl<B: OrmBackend + RuntimeRowDecoder> crate::db::Database<B> {
    /// Perform one current SELECT using existing auth-context/native RLS support.
    /// Missing and hidden rows both return `None`; duplicates fail without any
    /// record disclosure. Projection is exact. No retry, write or journal occurs.
    ///
    /// The caller supplies coherent trusted `auth`, authorizes fields/read intent
    /// and constructs the required row restriction. This is not a static policy
    /// wrapper. Cancellation uses the existing backend read/connection cleanup;
    /// no stronger snapshot or cross-call consistency guarantee is introduced.
    pub async fn execute_runtime_key_read(
        &self,
        request: &RuntimeKeyReadRequest,
        auth: Option<&DbAuthContext>,
    ) -> Result<Option<RuntimeRecord>, RuntimeKeyReadError> {
        use RuntimeKeyReadErrorCode as E;
        if !B::RUNTIME_ROW_DECODING_SUPPORTED
            || !matches!(
                B::DIALECT,
                DatabaseBackend::Sqlite | DatabaseBackend::Postgres
            )
        {
            return Err(RuntimeKeyReadError::new(E::UnsupportedBackend));
        }
        let (sql, values) = request.render(B::DIALECT, RuntimeRowLockMode::None, false)?;
        let rows = super::fetch_rows_with_auth::<B>(self.pool(), &sql, &values, auth)
            .await
            .map_err(key_read_backend_error)?;
        single_row(&rows)?
            .map(|row| {
                request
                    .projection
                    .decode_row::<B>(row)
                    .map_err(key_read_backend_error)
            })
            .transpose()
    }
}

/// Lock held by a transactional runtime point read until the transaction ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeRowLockMode {
    /// Use the active transaction's normal isolation.
    #[default]
    None,
    /// Keep the key stable on PostgreSQL. Use a held shared lock on SQL Server.
    ForKeyShare,
    /// Keep the row stable with a shared lock on PostgreSQL and SQL Server.
    ForShare,
    /// Acquire a PostgreSQL update lock or SQL Server update lock.
    ForUpdate,
}

impl RuntimeKeyReadRequest {
    fn render(
        &self,
        dialect: DatabaseBackend,
        lock: RuntimeRowLockMode,
        exists_only: bool,
    ) -> Result<(String, Vec<SqlValue>), RuntimeKeyReadError> {
        use RuntimeKeyReadErrorCode as E;
        validate(
            self.key.schema(),
            &self.key,
            &self.projection,
            &self.required_row,
            self.additional_filter.as_ref(),
            self.limits,
        )?;
        if dialect == DatabaseBackend::Mssql
            && !std::iter::once(&self.required_row)
                .chain(self.additional_filter.as_ref())
                .all(RuntimePredicate::mssql_predicate_supported)
        {
            return Err(RuntimeKeyReadError::new(E::InvalidPredicate));
        }
        let mut values = Vec::new();
        let mut conditions = vec![super::runtime_mutation::key_sql(
            dialect,
            self.key.fields(),
            &mut values,
        )];
        conditions.push(self.required_row.render(dialect, &mut values));
        if let Some(filter) = &self.additional_filter {
            conditions.push(filter.render(dialect, &mut values));
        }
        let bind_limit = if dialect == DatabaseBackend::Mssql {
            self.limits.max_bind_parameters.min(2000)
        } else {
            self.limits.max_bind_parameters
        };
        if values.len() > bind_limit {
            return Err(RuntimeKeyReadError::new(E::LimitExceeded));
        }
        let columns = if exists_only {
            format!("1 AS {}", dialect.quote_identifier("graphql_orm_present"))
        } else {
            self.projection
                .fields()
                .iter()
                .map(|field| dialect.quote_identifier(field.physical_column()))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let condition = conditions
            .into_iter()
            .map(|part| format!("({part})"))
            .collect::<Vec<_>>()
            .join(" AND ");
        let table = dialect.quote_identifier(self.key.collection().physical_table());
        let sql = match dialect {
            DatabaseBackend::Mssql => {
                let hints = match lock {
                    RuntimeRowLockMode::None => "",
                    RuntimeRowLockMode::ForKeyShare | RuntimeRowLockMode::ForShare => {
                        " WITH (HOLDLOCK, ROWLOCK)"
                    }
                    RuntimeRowLockMode::ForUpdate => " WITH (UPDLOCK, HOLDLOCK, ROWLOCK)",
                };
                format!("SELECT TOP (2) {columns} FROM {table}{hints} WHERE {condition}")
            }
            DatabaseBackend::Postgres => {
                let clause = match lock {
                    RuntimeRowLockMode::None => "",
                    RuntimeRowLockMode::ForKeyShare => " FOR KEY SHARE",
                    RuntimeRowLockMode::ForShare => " FOR SHARE",
                    RuntimeRowLockMode::ForUpdate => " FOR UPDATE",
                };
                format!("SELECT {columns} FROM {table} WHERE {condition} LIMIT 2{clause}")
            }
            _ => format!("SELECT {columns} FROM {table} WHERE {condition} LIMIT 2"),
        };
        Ok((sql, values))
    }
}

fn key_read_backend_error(source: impl StdError + Send + Sync + 'static) -> RuntimeKeyReadError {
    RuntimeKeyReadError::new(RuntimeKeyReadErrorCode::BackendFailure).with_source(source)
}

fn single_row<T>(rows: &[T]) -> Result<Option<&T>, RuntimeKeyReadError> {
    if rows.len() > 1 {
        return Err(RuntimeKeyReadError::new(
            RuntimeKeyReadErrorCode::UnexpectedMultiplicity,
        ));
    }
    Ok(rows.first())
}

impl<B: RuntimeMutationBackend> MutationContext<'_, B> {
    /// Read an exact, host-authorized projection by complete key on this transaction.
    ///
    /// This uses the active connection and its database authorization context. The host
    /// must authorize the current caller's collection, projection, and filter intent
    /// and encode row visibility in the request's required predicate, as for
    /// [`crate::db::Database::execute_runtime_key_read`]. Missing and filtered rows
    /// both return `None`. Multiple matching rows return an error.
    ///
    /// The lock applies to the requested collection row. For a write decision
    /// that depends on a related row's mutable columns, lock that row separately.
    /// Use `ForShare` or `ForUpdate` to block non-key updates on PostgreSQL.
    /// On PostgreSQL with RLS enabled, locking modes require the row to satisfy
    /// the table's `UPDATE` policy `USING` clause as well as `SELECT` policies
    /// (a caller without update rights receives `None`).
    /// SQL Server refuses string range predicates (`Lt`, `Lte`, `Gt`, `Gte`,
    /// `Between`) with [`RuntimeKeyReadErrorCode::InvalidPredicate`].
    /// SQLite requires [`TransactionMode::StateMachine`] for a locking mode so
    /// the immediate transaction has already excluded other writers.
    pub async fn execute_runtime_key_read_locked(
        &mut self,
        request: &RuntimeKeyReadRequest,
        lock: RuntimeRowLockMode,
    ) -> Result<Option<RuntimeRecord>, RuntimeKeyReadError> {
        let rows = self.fetch_runtime_key_rows(request, lock, false).await?;
        single_row(&rows)?
            .map(|row| {
                request
                    .projection
                    .decode_row_with(|field| B::decode_locked_point_read_value(row, field))
                    .map_err(key_read_backend_error)
            })
            .transpose()
    }

    /// Check for one visible row on the pinned transaction with the same authority,
    /// restrictions, limits, and lock as [`Self::execute_runtime_key_read_locked`].
    /// Uses the checked request without loading or decoding its projected fields.
    pub async fn execute_runtime_key_exists_locked(
        &mut self,
        request: &RuntimeKeyReadRequest,
        lock: RuntimeRowLockMode,
    ) -> Result<bool, RuntimeKeyReadError> {
        let rows = self.fetch_runtime_key_rows(request, lock, true).await?;
        Ok(single_row(&rows)?.is_some())
    }

    async fn fetch_runtime_key_rows(
        &mut self,
        request: &RuntimeKeyReadRequest,
        lock: RuntimeRowLockMode,
        exists_only: bool,
    ) -> Result<Vec<B::Row>, RuntimeKeyReadError> {
        use RuntimeKeyReadErrorCode as E;
        if !B::RUNTIME_LOCKED_POINT_READ_SUPPORTED
            || !matches!(
                B::DIALECT,
                DatabaseBackend::Sqlite | DatabaseBackend::Postgres | DatabaseBackend::Mssql
            )
        {
            return Err(RuntimeKeyReadError::new(E::UnsupportedBackend));
        }
        if B::DIALECT == DatabaseBackend::Sqlite
            && lock != RuntimeRowLockMode::None
            && self.transaction_mode() != TransactionMode::StateMachine
        {
            return Err(RuntimeKeyReadError::new(E::InvalidTransactionMode));
        }
        let (sql, values) = request.render(B::DIALECT, lock, exists_only)?;
        self.fetch_rows(&sql, &values)
            .await
            .map_err(key_read_backend_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::BoxFuture;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[derive(Clone, Copy)]
    struct Probe<const SUPPORTED: bool>;
    #[derive(Default)]
    struct State {
        calls: AtomicUsize,
        dropped: AtomicBool,
        wait: bool,
        fail: bool,
        sql: Mutex<String>,
        rows: Vec<String>,
    }
    impl<const SUPPORTED: bool> OrmBackend for Probe<SUPPORTED> {
        type Pool = Arc<State>;
        type Row = String;
        const DIALECT: DatabaseBackend = if SUPPORTED {
            DatabaseBackend::Sqlite
        } else {
            DatabaseBackend::Mssql
        };
        const READ_ONLY: bool = false;
        fn fetch_rows<'a>(
            pool: &'a Self::Pool,
            sql: &'a str,
            _: &'a [SqlValue],
        ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
            Box::pin(async move {
                pool.calls.fetch_add(1, Ordering::SeqCst);
                *pool.sql.lock().unwrap() = sql.into();
                struct Guard(Arc<State>);
                impl Drop for Guard {
                    fn drop(&mut self) {
                        self.0.dropped.store(true, Ordering::SeqCst);
                    }
                }
                let _guard = Guard(pool.clone());
                if pool.wait {
                    std::future::pending::<()>().await;
                }
                if pool.fail {
                    return Err(sqlx::Error::Protocol(
                        "SECRET SQL SELECT FROM hidden_table".into(),
                    ));
                }
                Ok(pool.rows.clone())
            })
        }
        fn try_get_i64(_: &Self::Row, _: &str) -> crate::Result<i64> {
            unreachable!()
        }
        fn try_get_f64(_: &Self::Row, _: &str) -> crate::Result<f64> {
            unreachable!()
        }
        fn try_get_string(row: &Self::Row, _: &str) -> crate::Result<String> {
            Ok(row.clone())
        }
        fn try_get_optional_i64(_: &Self::Row, _: &str) -> crate::Result<Option<i64>> {
            unreachable!()
        }
        fn try_get_optional_f64(_: &Self::Row, _: &str) -> crate::Result<Option<f64>> {
            unreachable!()
        }
        fn try_get_optional_string(row: &Self::Row, _: &str) -> crate::Result<Option<String>> {
            Ok(Some(row.clone()))
        }
    }
    impl<const SUPPORTED: bool> RuntimeRowDecoder for Probe<SUPPORTED> {
        const RUNTIME_ROW_DECODING_SUPPORTED: bool = SUPPORTED;
        fn decode_runtime_value(
            row: &Self::Row,
            _: &RuntimeFieldHandle,
        ) -> Result<RuntimeValue, RuntimeRecordError> {
            Ok(RuntimeValue::String(row.clone()))
        }
    }
    struct Deny;
    impl<const SUPPORTED: bool> EntityPolicy<Probe<SUPPORTED>> for Deny {
        fn can_access_entity<'a>(
            &'a self,
            _: Option<&'a async_graphql::Context<'_>>,
            _: &'a crate::db::Database<Probe<SUPPORTED>>,
            _: &'static str,
            _: Option<&'static str>,
            _: EntityAccessKind,
            _: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            Box::pin(async { Ok(false) })
        }
    }
    fn request() -> RuntimeKeyReadRequest {
        let field = |name: &str, kind| RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new(name).unwrap(),
            api_name: name.into(),
            physical_column: name.into(),
            value_kind: kind,
            nullable: false,
            unique: false,
            filterable: false,
            sortable: false,
            generated: false,
            default: None,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        };
        let schema = RuntimeSchema {
            repository_only: false,
            format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
            collections: vec![RuntimeCollection {
                node_identity: None,
                live_subscriptions: None,
                description: None,
                classification: None,
                id: CollectionId::new("rows").unwrap(),
                api_type_name: "Row".into(),
                api_plural_name: "Rows".into(),
                physical_table: "point_rows".into(),
                primary_key: vec![FieldId::new("id").unwrap()],
                append_only: false,
                retention_purge: false,
                fields: vec![
                    field("id", RuntimeValueKind::Integer),
                    field("label", RuntimeValueKind::String),
                ],
                relations: vec![],
                indexes: vec![],
                composite_unique: vec![],
                default_order: vec![],
                label_fields: Vec::new(),
                search: None,
            }],
        }
        .validate()
        .unwrap();
        let collection = schema
            .resolve_collection(&CollectionId::new("rows").unwrap())
            .unwrap();
        let id = schema
            .resolve_field(&collection, &FieldId::new("id").unwrap())
            .unwrap();
        let label = schema
            .resolve_field(&collection, &FieldId::new("label").unwrap())
            .unwrap();
        let key = schema
            .runtime_key(&collection, &[(id, RuntimeValue::Integer(42))])
            .unwrap();
        let projection = schema.resolve_projection(&collection, &[label]).unwrap();
        let row = schema
            .runtime_and(&collection, vec![], Default::default())
            .unwrap();
        schema
            .runtime_key_read_request(&key, &projection, &row, None, Default::default())
            .unwrap()
    }
    #[tokio::test]
    async fn unsupported_decoder_and_corrupted_request_fail_before_backend_io() {
        let state = Arc::new(State::default());
        let unsupported =
            crate::db::Database::<Probe<false>>::with_entity_policy(state.clone(), Deny);
        let mut request = request();
        assert_eq!(
            unsupported
                .execute_runtime_key_read(&request, None)
                .await
                .unwrap_err()
                .code(),
            RuntimeKeyReadErrorCode::UnsupportedBackend
        );
        let db = crate::db::Database::<Probe<true>>::with_entity_policy(state.clone(), Deny);
        request.limits.max_bind_parameters = 0;
        assert_eq!(
            db.execute_runtime_key_read(&request, None)
                .await
                .unwrap_err()
                .code(),
            RuntimeKeyReadErrorCode::LimitExceeded
        );
        assert_eq!(state.calls.load(Ordering::SeqCst), 0);
        #[cfg(feature = "_mssql")]
        assert_eq!(
            MssqlBackend::RUNTIME_ROW_DECODING_SUPPORTED,
            Probe::<false>::RUNTIME_ROW_DECODING_SUPPORTED
        );
    }
    #[cfg(feature = "_mssql")]
    #[tokio::test]
    async fn actual_mssql_pool_is_rejected_without_acquisition() {
        // Even a regression must target only this test's owned loopback socket,
        // never a default SQL Server endpoint or an application database.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut config = crate::tiberius::Config::new();
        config.host("127.0.0.1");
        config.port(listener.local_addr().unwrap().port());
        let pool = crate::db::mssql::MssqlPool::new(config);
        let db = crate::db::Database::<MssqlBackend>::new(pool);
        let request = request();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            db.execute_runtime_key_read(&request, None),
        )
        .await
        .expect("unsupported MSSQL must reject before any acquisition wait");
        assert_eq!(
            result.unwrap_err().code(),
            RuntimeKeyReadErrorCode::UnsupportedBackend
        );
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    #[tokio::test]
    async fn cancellation_drops_the_one_read_without_retry() {
        let state = Arc::new(State {
            wait: true,
            ..Default::default()
        });
        let db = crate::db::Database::<Probe<true>>::with_entity_policy(state.clone(), Deny);
        let request = request();
        let mut future = Box::pin(db.execute_runtime_key_read(&request, None));
        assert!(matches!(
            futures::poll!(&mut future),
            std::task::Poll::Pending
        ));
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
        drop(future);
        assert!(state.dropped.load(Ordering::SeqCst));
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn exact_select_and_backend_sources_remain_redacted() {
        let state = Arc::new(State {
            fail: true,
            ..Default::default()
        });
        let db = crate::db::Database::<Probe<true>>::with_entity_policy(state.clone(), Deny);
        let error = db
            .execute_runtime_key_read(&request(), None)
            .await
            .unwrap_err();
        assert_eq!(error.code(), RuntimeKeyReadErrorCode::BackendFailure);
        assert!(StdError::source(&error).is_some());
        assert!(!format!("{error} {error:?}").contains("SECRET"));
        let sql = state.sql.lock().unwrap();
        assert!(sql.starts_with("SELECT \"label\" FROM "));
        assert!(sql.ends_with(" LIMIT 2"));
        assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn render_locked_point_reads_and_mssql_guardrails() {
        let req = request();
        for (lock, pg_suffix, mssql_hint) in [
            (RuntimeRowLockMode::None, "", ""),
            (
                RuntimeRowLockMode::ForKeyShare,
                " FOR KEY SHARE",
                " WITH (HOLDLOCK, ROWLOCK)",
            ),
            (
                RuntimeRowLockMode::ForShare,
                " FOR SHARE",
                " WITH (HOLDLOCK, ROWLOCK)",
            ),
            (
                RuntimeRowLockMode::ForUpdate,
                " FOR UPDATE",
                " WITH (UPDLOCK, HOLDLOCK, ROWLOCK)",
            ),
        ] {
            let (pg_read, pg_vals) = req.render(DatabaseBackend::Postgres, lock, false).unwrap();
            assert_eq!(pg_vals.len(), 1);
            assert!(pg_read.starts_with("SELECT \"label\" FROM \"point_rows\" WHERE "));
            assert!(pg_read.ends_with(&format!(" LIMIT 2{pg_suffix}")));

            let (pg_exists, _) = req.render(DatabaseBackend::Postgres, lock, true).unwrap();
            assert!(
                pg_exists.starts_with("SELECT 1 AS \"graphql_orm_present\" FROM \"point_rows\"")
            );
            assert!(pg_exists.ends_with(&format!(" LIMIT 2{pg_suffix}")));

            let (mssql_read, mssql_vals) = req.render(DatabaseBackend::Mssql, lock, false).unwrap();
            assert_eq!(mssql_vals.len(), 1);
            assert!(mssql_read.starts_with(&format!(
                "SELECT TOP (2) [label] FROM [point_rows]{mssql_hint} WHERE "
            )));

            let (mssql_exists, _) = req.render(DatabaseBackend::Mssql, lock, true).unwrap();
            assert!(mssql_exists.starts_with(&format!(
                "SELECT TOP (2) 1 AS [graphql_orm_present] FROM [point_rows]{mssql_hint} WHERE "
            )));

            let (sqlite_read, _) = req.render(DatabaseBackend::Sqlite, lock, false).unwrap();
            assert!(sqlite_read.starts_with("SELECT \"label\" FROM \"point_rows\" WHERE "));
            assert!(sqlite_read.ends_with(" LIMIT 2"));
        }

        let mode_err = RuntimeKeyReadError::new(RuntimeKeyReadErrorCode::InvalidTransactionMode);
        assert_eq!(mode_err.code().as_str(), "invalid_transaction_mode");
        assert!(format!("{mode_err}").contains("invalid_transaction_mode"));
        assert!(format!("{mode_err:?}").contains("InvalidTransactionMode"));

        // Non-filterable relation correlation key is valid; MSSQL pattern/bind guardrails reject.
        let field = |id: &str, name: &str, kind, filterable| RuntimeField {
            description: None,
            classification: None,
            export: None,
            id: FieldId::new(id).unwrap(),
            api_name: name.into(),
            physical_column: name.into(),
            value_kind: kind,
            nullable: false,
            unique: false,
            filterable,
            sortable: false,
            generated: false,
            default: None,
            format: None,
            auto_timestamp: None,
            auto_actor: None,
        };
        let schema = RuntimeSchema {
            repository_only: true,
            format_version: RUNTIME_SCHEMA_FORMAT_VERSION,
            collections: vec![
                RuntimeCollection {
                    id: CollectionId::new("parents").unwrap(),
                    api_type_name: "Parent".into(),
                    api_plural_name: "Parents".into(),
                    physical_table: "parents".into(),
                    primary_key: vec![FieldId::new("parent_id").unwrap()],
                    fields: vec![
                        field("parent_id", "id", RuntimeValueKind::String, false),
                        field("parent_scope", "scope", RuntimeValueKind::String, true),
                    ],
                    relations: vec![],
                    indexes: vec![],
                    composite_unique: vec![],
                    default_order: vec![],
                    label_fields: vec![],
                    search: None,
                    node_identity: None,
                    live_subscriptions: None,
                    classification: None,
                    description: None,
                    append_only: false,
                    retention_purge: false,
                },
                RuntimeCollection {
                    id: CollectionId::new("children").unwrap(),
                    api_type_name: "Child".into(),
                    api_plural_name: "Children".into(),
                    physical_table: "children".into(),
                    primary_key: vec![FieldId::new("child_id").unwrap()],
                    fields: vec![
                        field("child_id", "id", RuntimeValueKind::Integer, false),
                        field(
                            "child_parent_id",
                            "parent_id",
                            RuntimeValueKind::String,
                            false,
                        ),
                        field("child_title", "title", RuntimeValueKind::String, true),
                    ],
                    relations: vec![RuntimeRelation {
                        id: RelationId::new("parent").unwrap(),
                        api_name: "parent".into(),
                        target: CollectionId::new("parents").unwrap(),
                        key_pairs: vec![RelationKeyPair {
                            source: FieldId::new("child_parent_id").unwrap(),
                            target: FieldId::new("parent_id").unwrap(),
                        }],
                        cardinality: RelationCardinality::One,
                        enforce_foreign_key: false,
                        on_delete: None,
                        description: None,
                        classification: None,
                        export: None,
                        join: None,
                    }],
                    indexes: vec![],
                    composite_unique: vec![],
                    default_order: vec![],
                    label_fields: vec![],
                    search: None,
                    node_identity: None,
                    live_subscriptions: None,
                    classification: None,
                    description: None,
                    append_only: false,
                    retention_purge: false,
                },
            ],
        }
        .validate()
        .unwrap();
        let parents = schema
            .resolve_collection(&CollectionId::new("parents").unwrap())
            .unwrap();
        let parent_id_f = schema
            .resolve_field(&parents, &FieldId::new("parent_id").unwrap())
            .unwrap();
        let parent_scope_f = schema
            .resolve_field(&parents, &FieldId::new("parent_scope").unwrap())
            .unwrap();
        let children = schema
            .resolve_collection(&CollectionId::new("children").unwrap())
            .unwrap();
        let child_id_f = schema
            .resolve_field(&children, &FieldId::new("child_id").unwrap())
            .unwrap();
        let child_title_f = schema
            .resolve_field(&children, &FieldId::new("child_title").unwrap())
            .unwrap();
        let parent_rel = schema
            .resolve_relation(&children, &RelationId::new("parent").unwrap())
            .unwrap();

        let parent_scope_eq = schema
            .runtime_compare(
                &parents,
                &parent_scope_f,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String("north".into()),
                Default::default(),
            )
            .unwrap();
        let rel_pred = schema
            .runtime_relation_filter(
                &children,
                &parent_rel,
                RuntimeRelationQuantifier::Is,
                Some(parent_scope_eq.clone()),
                Some(parent_scope_eq),
                Default::default(),
            )
            .unwrap();
        let child_key = schema
            .runtime_key(&children, &[(child_id_f, RuntimeValue::Integer(1))])
            .unwrap();
        let child_proj = schema
            .resolve_projection(&children, &[child_title_f])
            .unwrap();
        let child_req = schema
            .runtime_key_read_request(&child_key, &child_proj, &rel_pred, None, Default::default())
            .expect("non-filterable relation correlation key must be accepted");
        assert!(
            child_req
                .render(
                    DatabaseBackend::Postgres,
                    RuntimeRowLockMode::ForShare,
                    false
                )
                .is_ok()
        );

        // String key on MSSQL includes sargable seek predicate alongside exact BIN2 check.
        let parent_key = schema
            .runtime_key(
                &parents,
                &[(parent_id_f, RuntimeValue::String("p1".into()))],
            )
            .unwrap();
        let parent_proj = schema
            .resolve_projection(&parents, std::slice::from_ref(&parent_scope_f))
            .unwrap();
        let true_pred = schema
            .runtime_and(&parents, vec![], Default::default())
            .unwrap();
        let parent_req = schema
            .runtime_key_read_request(
                &parent_key,
                &parent_proj,
                &true_pred,
                None,
                Default::default(),
            )
            .unwrap();
        let (mssql_pk_sql, mssql_pk_vals) = parent_req
            .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, false)
            .unwrap();
        assert_eq!(mssql_pk_vals.len(), 1);
        assert!(mssql_pk_sql.contains("[id] = @P1 AND (CONVERT(nvarchar(max), [id]) COLLATE Latin1_General_100_BIN2 = CONVERT(nvarchar(max), @P1) COLLATE Latin1_General_100_BIN2"));

        // String relation correlation on MSSQL emits sargable equality plus explicit BIN2 on both sides.
        let (mssql_rel_sql, _) = child_req
            .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
            .unwrap();
        assert!(
            mssql_rel_sql.contains(
                "[graphql_orm_relation_0].[id] = [children].[parent_id] AND (CONVERT(nvarchar(max), [graphql_orm_relation_0].[id]) COLLATE Latin1_General_100_BIN2 = CONVERT(nvarchar(max), [children].[parent_id]) COLLATE Latin1_General_100_BIN2"
            ),
            "expected sargable string relation correlation with BIN2 on both sides, got: {mssql_rel_sql}"
        );

        // String equality/pattern/membership predicates on MSSQL apply BIN2 to both sides.
        for op in [
            RuntimeScalarOperator::Eq,
            RuntimeScalarOperator::Ne,
            RuntimeScalarOperator::Contains,
            RuntimeScalarOperator::StartsWith,
            RuntimeScalarOperator::EndsWith,
        ] {
            let cmp = schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    op,
                    RuntimeValue::String("north".into()),
                    Default::default(),
                )
                .unwrap();
            let req = schema
                .runtime_key_read_request(&parent_key, &parent_proj, &cmp, None, Default::default())
                .unwrap();
            let (sql, _) = req
                .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                .unwrap();
            assert!(
                sql.contains("CONVERT(nvarchar(max), @P2) COLLATE Latin1_General_100_BIN2"),
                "expected explicit BIN2 on bound value for {op:?}, got: {sql}"
            );
        }

        // MSSQL refuses string range comparisons (UTF-16 code-unit order diverges from
        // Unicode code-point order on supplementary characters), including under NOT,
        // additional_filter, and inside relation predicates.
        let string_range_predicates = [
            schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    RuntimeScalarOperator::Lt,
                    RuntimeValue::String("z".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    RuntimeScalarOperator::Lte,
                    RuntimeValue::String("z".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    RuntimeScalarOperator::Gt,
                    RuntimeValue::String("a".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    RuntimeScalarOperator::Gte,
                    RuntimeValue::String("a".into()),
                    Default::default(),
                )
                .unwrap(),
            schema
                .runtime_between(
                    &parents,
                    &parent_scope_f,
                    RuntimeValue::String("a".into()),
                    RuntimeValue::String("z".into()),
                    Default::default(),
                )
                .unwrap(),
        ];
        for range_pred in &string_range_predicates {
            let direct_req = schema
                .runtime_key_read_request(
                    &parent_key,
                    &parent_proj,
                    range_pred,
                    None,
                    Default::default(),
                )
                .unwrap();
            assert_eq!(
                direct_req
                    .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );
            assert!(
                direct_req
                    .render(
                        DatabaseBackend::Postgres,
                        RuntimeRowLockMode::ForShare,
                        true
                    )
                    .is_ok()
            );
            assert!(
                direct_req
                    .render(DatabaseBackend::Sqlite, RuntimeRowLockMode::ForShare, true)
                    .is_ok()
            );

            let additional_req = schema
                .runtime_key_read_request(
                    &parent_key,
                    &parent_proj,
                    &true_pred,
                    Some(range_pred),
                    Default::default(),
                )
                .unwrap();
            assert_eq!(
                additional_req
                    .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );

            let negated = schema
                .runtime_not(&parents, range_pred.clone(), Default::default())
                .unwrap();
            let negated_req = schema
                .runtime_key_read_request(
                    &parent_key,
                    &parent_proj,
                    &negated,
                    None,
                    Default::default(),
                )
                .unwrap();
            assert_eq!(
                negated_req
                    .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );

            let rel_filter_range = schema
                .runtime_relation_filter(
                    &children,
                    &parent_rel,
                    RuntimeRelationQuantifier::Is,
                    Some(range_pred.clone()),
                    None,
                    Default::default(),
                )
                .unwrap();
            let rel_filter_req = schema
                .runtime_key_read_request(
                    &child_key,
                    &child_proj,
                    &rel_filter_range,
                    None,
                    Default::default(),
                )
                .unwrap();
            assert_eq!(
                rel_filter_req
                    .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );

            let rel_grant_range = schema
                .runtime_relation_filter(
                    &children,
                    &parent_rel,
                    RuntimeRelationQuantifier::Is,
                    None,
                    Some(range_pred.clone()),
                    Default::default(),
                )
                .unwrap();
            let rel_grant_req = schema
                .runtime_key_read_request(
                    &child_key,
                    &child_proj,
                    &rel_grant_range,
                    None,
                    Default::default(),
                )
                .unwrap();
            assert_eq!(
                rel_grant_req
                    .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );
        }

        // MSSQL pattern guardrails reject U+0000 and >8000 UTF-16 code units.
        for bad in ["a\0b".to_owned(), "x".repeat(8001)] {
            let pat = schema
                .runtime_compare(
                    &parents,
                    &parent_scope_f,
                    RuntimeScalarOperator::Contains,
                    RuntimeValue::String(bad),
                    Default::default(),
                )
                .unwrap();
            let req = schema
                .runtime_key_read_request(&parent_key, &parent_proj, &pat, None, Default::default())
                .unwrap();
            assert_eq!(
                req.render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                    .unwrap_err()
                    .code(),
                RuntimeKeyReadErrorCode::InvalidPredicate,
            );
            assert!(
                req.render(
                    DatabaseBackend::Postgres,
                    RuntimeRowLockMode::ForShare,
                    true
                )
                .is_ok()
            );
        }

        // MSSQL enforces the 2,000-parameter ceiling even with looser request limits.
        let loose = RuntimeQueryLimits {
            max_values_per_list: 2500,
            max_bind_parameters: 2500,
            ..Default::default()
        };
        let big_list = schema
            .runtime_list(
                &parents,
                &parent_scope_f,
                RuntimeListOperator::In,
                (0..2000)
                    .map(|i| RuntimeValue::String(format!("s{i}")))
                    .collect(),
                loose,
            )
            .unwrap();
        let big_req = schema
            .runtime_key_read_request(&parent_key, &parent_proj, &big_list, None, loose)
            .unwrap();
        assert_eq!(
            big_req
                .render(DatabaseBackend::Mssql, RuntimeRowLockMode::ForShare, true)
                .unwrap_err()
                .code(),
            RuntimeKeyReadErrorCode::LimitExceeded,
        );
    }
}
