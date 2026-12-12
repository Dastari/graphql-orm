#![deny(missing_docs)]

//! Schema-bound, single-record writes on an ORM-owned pinned transaction.
use super::runtime_query::{placeholder, value_bind};
use super::*;
use crate::graphql::errors::{OrmErrorCode, OrmPublicError};
use futures::future::BoxFuture;
use std::{collections::BTreeSet, fmt, sync::Arc};

#[path = "runtime_mutation_dependents.rs"]
mod dependents;
pub use dependents::{
    RUNTIME_DEPENDENT_MAX_DEPTH, RUNTIME_DEPENDENT_MAX_ROWS, RuntimeDependentCause,
    RuntimeDependentLimits,
};

/// Safe runtime mutation category. No variant contains caller values or SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RuntimeMutationErrorCode {
    /// The request is malformed: a value of the wrong kind, `NULL` for a non-null field, an
    /// incomplete key, a handle that does not resolve, or another request defect.
    InvalidInput,
    /// A create omits a non-nullable field that has no default and no automatic value.
    MissingRequired,
    /// The request supplies a field it may not set: a generated field, an automatic timestamp,
    /// an identity version field, an actor stamp without actor assignment, or a primary-key
    /// field on update.
    FieldDenied,
    /// The host authority refused the write, or a requested link target is missing or not
    /// visible. Missing and hidden rows are not distinguished.
    Denied,
    /// No row matches the key and the authorized row predicate.
    NotFound,
    /// A link removal affected a different number of rows than planned, because the links
    /// changed concurrently.
    Conflict,
    /// The database refused the write for a constraint (unique, foreign key, check).
    ConstraintViolation,
    /// The collection is append-only: updates and deletes are refused.
    AppendOnly,
    /// The backend cannot run runtime mutations. SQL Server is not supported.
    UnsupportedBackend,
    /// The collection has a generated field that is not a `Uuid`; only generated UUID fields
    /// are supported by runtime writes.
    UnsupportedGeneration,
    /// A delete would trigger a cascading or set-null foreign-key action and the request did
    /// not opt into dependent changes.
    UnsupportedCascade,
    /// A handle, key, grant or predicate belongs to a different schema or collection than the
    /// request.
    SchemaMismatch,
    /// A configured [`RuntimeMutationLimits`] bound was exceeded: input fields, key fields,
    /// value or record bytes, JSON depth, or a dependent or link row limit.
    LimitExceeded,
    /// The database asked for the transaction to be retried (deadlock, serialization failure or
    /// a busy lock). Retry the whole transaction; the public error is marked retryable.
    RetryableTransaction,
    /// A host mutation hook failed. The ORM does not raise this itself: hosts return it from
    /// [`RuntimeMutationHook::before_commit`].
    HookFailed,
    /// The database failed unexpectedly, or an internal consistency check failed.
    DatabaseFailed,
    /// The commit's outcome is unknown. Nothing in this crate constructs it; it is reserved for
    /// hosts that run their own commit. Maps to an internal public error.
    CommitUnknown,
}
impl RuntimeMutationErrorCode {
    /// Stable machine code.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::MissingRequired => "missing_required",
            Self::FieldDenied => "field_denied",
            Self::Denied => "denied",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::ConstraintViolation => "constraint_violation",
            Self::AppendOnly => "append_only",
            Self::UnsupportedBackend => "unsupported_backend",
            Self::UnsupportedGeneration => "unsupported_generation",
            Self::UnsupportedCascade => "unsupported_cascade",
            Self::SchemaMismatch => "schema_mismatch",
            Self::LimitExceeded => "limit_exceeded",
            Self::RetryableTransaction => "retryable_transaction",
            Self::HookFailed => "hook_failed",
            Self::DatabaseFailed => "database_failed",
            Self::CommitUnknown => "commit_unknown",
        }
    }
}
/// Redacted mutation failure. The source is available only through trusted error inspection.
pub struct RuntimeMutationError {
    code: RuntimeMutationErrorCode,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}
impl RuntimeMutationError {
    /// Construct an explicit fail-closed host decision.
    pub fn new(code: RuntimeMutationErrorCode) -> Self {
        Self { code, source: None }
    }
    /// Safe category.
    pub fn code(&self) -> RuntimeMutationErrorCode {
        self.code
    }
    /// Retain a trusted diagnostic source without exposing it in formatting.
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}
impl fmt::Debug for RuntimeMutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("RuntimeMutationError")
            .field(&self.code)
            .finish()
    }
}
impl fmt::Display for RuntimeMutationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code.as_str())
    }
}
impl std::error::Error for RuntimeMutationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source.as_deref().map(|e| e as _)
    }
}
impl From<RuntimeRecordError> for RuntimeMutationError {
    fn from(e: RuntimeRecordError) -> Self {
        let code = if e.code() == RuntimeRecordErrorCode::SchemaMismatch {
            RuntimeMutationErrorCode::SchemaMismatch
        } else {
            RuntimeMutationErrorCode::InvalidInput
        };
        Self::new(code).with_source(e)
    }
}
impl From<RuntimeMutationError> for OrmPublicError {
    fn from(e: RuntimeMutationError) -> Self {
        use RuntimeMutationErrorCode as C;
        let code = match e.code {
            C::Denied | C::FieldDenied => OrmErrorCode::Forbidden,
            C::NotFound => OrmErrorCode::NotFound,
            C::Conflict => OrmErrorCode::Conflict,
            C::ConstraintViolation => OrmErrorCode::ConstraintViolation,
            C::RetryableTransaction => OrmErrorCode::ServiceUnavailable,
            C::DatabaseFailed | C::CommitUnknown | C::HookFailed => OrmErrorCode::InternalError,
            _ => OrmErrorCode::InvalidInput,
        };
        let mut public = Self::with_message(code, e.code.as_str());
        public.runtime_mutation_code = Some(e.code.as_str());
        public.retryable = e.code == C::RetryableTransaction;
        public
    }
}
fn err(code: RuntimeMutationErrorCode) -> RuntimeMutationError {
    RuntimeMutationError::new(code)
}
fn database_error<B: WriteBackend>(e: sqlx::Error) -> RuntimeMutationError {
    let code = if B::is_retryable_write_error(&e) {
        RuntimeMutationErrorCode::RetryableTransaction
    } else if OrmPublicError::from_sqlx(&e).code == OrmErrorCode::ConstraintViolation {
        RuntimeMutationErrorCode::ConstraintViolation
    } else {
        RuntimeMutationErrorCode::DatabaseFailed
    };
    err(code).with_source(e)
}

/// Bounds enforced before protected I/O and when decoding authoritative records.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeMutationLimits {
    /// Most fields one create or update request may set. Default 128.
    pub max_input_fields: usize,
    /// Most primary-key fields a collection may have for a mutation. Default 16.
    pub max_key_fields: usize,
    /// Largest serialized size of one value in bytes (its JSON encoding). Default 1 MiB.
    pub max_value_bytes: usize,
    /// Largest serialized size of the fields one request sets, or of a record read back, in
    /// bytes. Default 4 MiB.
    pub max_record_bytes: usize,
    /// Deepest nesting of a JSON value; the top-level value is depth 1. Default 32.
    pub max_json_depth: usize,
    /// Limits for the predicates and reads a mutation performs (`expected` predicates and
    /// return projections).
    pub query: RuntimeQueryLimits,
}
impl Default for RuntimeMutationLimits {
    fn default() -> Self {
        Self {
            max_input_fields: 128,
            max_key_fields: 16,
            max_value_bytes: 1024 * 1024,
            max_record_bytes: 4 * 1024 * 1024,
            max_json_depth: 32,
            query: RuntimeQueryLimits::default(),
        }
    }
}
/// Exact operation; no bulk, nested writes or implicit upsert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeMutationAction {
    /// Insert one row.
    Create,
    /// Update one row by complete primary key.
    Update,
    /// Delete one row by complete primary key.
    Delete,
}
/// Complete, non-null primary key bound to a validated schema.
#[derive(Clone)]
pub struct RuntimeKey {
    schema: Arc<ValidatedRuntimeSchema>,
    collection: RuntimeCollectionHandle,
    fields: Vec<(RuntimeFieldHandle, RuntimeValue)>,
}
/// Immutable validated mutation request. Omission is distinct from SQL NULL.
#[derive(Clone)]
pub struct RuntimeMutationRequest {
    schema: Arc<ValidatedRuntimeSchema>,
    collection: RuntimeCollectionHandle,
    action: RuntimeMutationAction,
    fields: Vec<(RuntimeFieldHandle, RuntimeValue)>,
    key: Option<RuntimeKey>,
    expected: Option<RuntimePredicate>,
    returning: Option<RuntimeProjection>,
    limits: RuntimeMutationLimits,
    dependents: Option<RuntimeDependentLimits>,
    cause: Option<RuntimeDependentCause>,
    links: Option<links::LinkSpec>,
    /// Link changes a create or update applies to its written row in the same transaction.
    attached: Vec<links::LinkSpec>,
    /// For the link mutation of an attached change, the action of the write it belongs to.
    link_parent: Option<RuntimeMutationAction>,
    max_delete_links: usize,
}
macro_rules! redacted_debug {
    ($($ty:ty),+ $(,)?) => {$(impl fmt::Debug for $ty {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(concat!(stringify!($ty), "([redacted])")) }
    })+};
}
redacted_debug!(RuntimeKey, RuntimeMutationRequest);

#[path = "runtime_mutation_links.rs"]
mod links;
pub use links::{
    RUNTIME_DEFAULT_MAX_DELETE_LINKS, RUNTIME_DEFAULT_MAX_LINK_KEYS, RuntimeLink,
    RuntimeLinkChange, RuntimeLinkCheck, RuntimeLinkEffect, RuntimeLinkVisibilityCheck,
};
impl RuntimeKey {
    /// Validated schema identity of this complete key; contains no key values.
    pub fn schema_fingerprint(&self) -> SchemaFingerprint {
        self.schema.fingerprint()
    }
    pub(super) fn schema(&self) -> &ValidatedRuntimeSchema {
        &self.schema
    }

    pub(super) fn validate(&self) -> Result<(), RuntimeMutationError> {
        let ordered = checked_key_fields(&self.schema, &self.collection, &self.fields)?;
        if ordered != self.fields {
            return Err(err(RuntimeMutationErrorCode::InvalidInput));
        }
        Ok(())
    }

    /// Complete key members in declared primary-key order; trusted host use only.
    pub fn fields(&self) -> &[(RuntimeFieldHandle, RuntimeValue)] {
        &self.fields
    }
    /// The collection the key belongs to.
    pub fn collection(&self) -> &RuntimeCollectionHandle {
        &self.collection
    }
}
/// Borrowed intent. Hosts must validate their complete policy/public revision here.
#[derive(Clone, Copy)]
pub struct RuntimeWriteIntent<'a> {
    request: &'a RuntimeMutationRequest,
}
impl<'a> RuntimeWriteIntent<'a> {
    /// The write's action.
    pub fn action(self) -> RuntimeMutationAction {
        self.request.action
    }
    /// The collection being written.
    pub fn collection(self) -> &'a RuntimeCollectionHandle {
        &self.request.collection
    }
    /// The fields the request sets, in request order. Omission is distinct from `NULL`.
    pub fn fields(self) -> &'a [(RuntimeFieldHandle, RuntimeValue)] {
        &self.request.fields
    }
    /// The complete primary key of an update or delete; `None` for a create.
    pub fn key(self) -> Option<&'a RuntimeKey> {
        self.request.key.as_ref()
    }
    /// The optimistic-concurrency predicate the target row must satisfy, if any.
    pub fn expected(self) -> Option<&'a RuntimePredicate> {
        self.request.expected.as_ref()
    }
    /// The projection the caller asked to have returned, if any. The host's return grant
    /// narrows it.
    pub fn returning(self) -> Option<&'a RuntimeProjection> {
        self.request.returning.as_ref()
    }
    /// Why the ORM performs this write. `None` for the requested row itself;
    /// present for each Cascade/SetNull dependent change of an opted-in delete.
    pub fn cause(self) -> Option<&'a RuntimeDependentCause> {
        self.request.cause.as_ref()
    }
    /// Every requested link change of this write: the one change of a link mutation, or the
    /// changes attached to a create or update
    /// ([`RuntimeMutationRequest::with_link_change`]). Empty otherwise. A link mutation writes
    /// no fields; each change's exact delta reaches [`RuntimeWriteAuthority::authorize_links`]
    /// through its own link mutation of the written row.
    pub fn links(
        self,
    ) -> impl Iterator<Item = (&'a RuntimeRelationHandle, &'a RuntimeLinkChange)> + 'a {
        self.request
            .link_change()
            .into_iter()
            .chain(self.request.attached_link_changes())
    }
    /// For the link mutation that applies a change attached to a create or update, that
    /// write's action (`Create` or `Update`). `None` for a standalone link mutation and for
    /// every other write.
    pub fn link_parent(self) -> Option<RuntimeMutationAction> {
        self.request.link_parent
    }
}
/// Authoritative preimage from the pinned transaction, never a caller preview.
pub struct RuntimePreimageCheck<'a> {
    /// The intent that was authorized.
    pub intent: RuntimeWriteIntent<'a>,
    /// The row exactly as read from the pinned transaction, under lock.
    pub record: &'a RuntimeRecord,
}
/// Actual staged result, including defaults; delete uses its authorized preimage.
pub struct RuntimeResultCheck<'a> {
    /// The intent that was authorized.
    pub intent: RuntimeWriteIntent<'a>,
    /// The authorized preimage of an update or delete; `None` for a create.
    pub preimage: Option<&'a RuntimeRecord>,
    /// The staged row as stored, including defaults.
    pub record: &'a RuntimeRecord,
}
redacted_debug!(
    RuntimeWriteIntent<'_>,
    RuntimePreimageCheck<'_>,
    RuntimeResultCheck<'_>
);
/// Explicit approval of the entire intent, internal policy projection and row restriction.
///
/// It also carries the host's acting principal for
/// [actor stamps](super::RuntimeAutoActor) ([`Self::with_actor`]) and whether the
/// request itself may assign them ([`Self::with_actor_assignment`]).
pub struct RuntimeWriteGrant {
    projection: RuntimeProjection,
    predicate: Option<RuntimePredicate>,
    actor: Option<RuntimeValue>,
    actor_assignment: bool,
}
impl RuntimeWriteGrant {
    #[cfg(feature = "runtime-graphql")]
    pub(crate) fn graphql_restrict(
        self,
        schema: &ValidatedRuntimeSchema,
        collection: &RuntimeCollectionHandle,
        visibility: Option<RuntimePredicate>,
        limits: RuntimeQueryLimits,
    ) -> Result<Self, RuntimeMutationError> {
        let predicate = match (self.predicate, visibility) {
            (Some(a), Some(b)) => Some(
                schema
                    .runtime_and(collection, vec![a, b], limits)
                    .map_err(|e| err(RuntimeMutationErrorCode::InvalidInput).with_source(e))?,
            ),
            (a, b) => a.or(b),
        };
        let restricted = Self::new(self.projection, predicate)?;
        Ok(Self {
            actor: self.actor,
            actor_assignment: self.actor_assignment,
            ..restricted
        })
    }

    /// Reject cross-schema/collection predicates; this does not narrow input approval.
    pub fn new(
        projection: RuntimeProjection,
        predicate: Option<RuntimePredicate>,
    ) -> Result<Self, RuntimeMutationError> {
        if predicate.as_ref().is_some_and(|p| {
            !p.belongs_to(
                projection.schema_fingerprint(),
                projection.collection().id(),
            )
        }) {
            return Err(err(RuntimeMutationErrorCode::SchemaMismatch));
        }
        Ok(Self {
            projection,
            predicate,
            actor: None,
            actor_assignment: false,
        })
    }

    /// The acting principal a create writes into every actor-stamped field
    /// ([`RuntimeField::auto_actor`](super::RuntimeField::auto_actor)) the request
    /// does not supply. Without it those fields are written NULL.
    ///
    /// The value is checked against each actor-stamped field's value kind when the
    /// write is prepared, before any SQL write; a mismatch refuses the write with
    /// `invalid_input`. Updates never write the actor.
    #[must_use]
    pub fn with_actor(mut self, actor: RuntimeValue) -> Self {
        self.actor = Some(actor);
        self
    }

    /// Permit the request itself to supply actor-stamped fields on create and
    /// update. Without it, a request that supplies one is refused with
    /// `field_denied` before any SQL write. A supplied value takes precedence
    /// over [`Self::with_actor`].
    #[must_use]
    pub fn with_actor_assignment(mut self) -> Self {
        self.actor_assignment = true;
        self
    }
}
/// Explicit final-row approval and exact authorized return projection.
pub struct RuntimeReturnGrant {
    projection: Option<RuntimeProjection>,
}
impl RuntimeReturnGrant {
    /// A grant returning the fields of `projection`, or no fields for `None`.
    pub fn new(projection: Option<RuntimeProjection>) -> Self {
        Self { projection }
    }
}
redacted_debug!(RuntimeWriteGrant, RuntimeReturnGrant);
/// Required host authority; there is no default allow implementation.
pub trait RuntimeWriteAuthority<B: RuntimeMutationBackend>: Send + Sync {
    /// Approves the request before any SQL write. The returned grant bounds the row predicate
    /// and the fields the ORM may read back. Return an error to refuse the write.
    fn authorize_intent<'a>(
        &'a self,
        check: RuntimeWriteIntent<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> BoxFuture<'a, Result<RuntimeWriteGrant, RuntimeMutationError>>;
    /// Approves the row read from the pinned transaction (under lock) before an update or
    /// delete changes it. Return an error to refuse the write.
    fn authorize_preimage<'a>(
        &'a self,
        check: RuntimePreimageCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>>;
    /// Approves the staged result after the write and fixes the projection a caller may
    /// receive. Called with the authorized preimage for a delete. Return an error to roll the
    /// transaction back.
    fn authorize_result<'a>(
        &'a self,
        check: RuntimeResultCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> BoxFuture<'a, Result<RuntimeReturnGrant, RuntimeMutationError>>;
    /// Approve a many-to-many write before any write. A link mutation presents
    /// every requested target (`requested_add`, `requested_remove`) as well as the
    /// effective delta over visible links (`added`, `removed`). Decide on the
    /// requested targets so the outcome never depends on whether a hidden link
    /// exists. The ORM has already refused, with `denied`, any requested target
    /// that is missing or fails [`Self::link_target_visibility`], so every
    /// requested target is an existing visible row. A delete presents every link of the deleted row as `removed`,
    /// visible or not, described from the join relation's declaring (source) side
    /// even when the deleted row is the target. Denies by default, so a host must
    /// opt in before links can change.
    fn authorize_links<'a>(
        &'a self,
        check: RuntimeLinkCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>> {
        let _ = (check, tx);
        Box::pin(async { Err(err(RuntimeMutationErrorCode::Denied)) })
    }
    /// Row predicate on the join relation's target collection naming the targets
    /// a link mutation may see. Links to other targets are never read, counted,
    /// replaced or removed by the mutation, and naming one fails with `denied`
    /// exactly as naming a missing row does; `None` makes every existing target
    /// visible. Denies by default.
    fn link_target_visibility<'a>(
        &'a self,
        check: RuntimeLinkVisibilityCheck<'a>,
        tx: &'a mut MutationContext<'_, B>,
    ) -> BoxFuture<'a, Result<Option<RuntimePredicate>, RuntimeMutationError>> {
        let _ = (check, tx);
        Box::pin(async { Err(err(RuntimeMutationErrorCode::Denied)) })
    }
}
/// Pending work, not committed success or an event. Only the runner establishes commit.
pub struct RuntimeMutationEffect {
    action: RuntimeMutationAction,
    collection: RuntimeCollectionHandle,
    record: Option<RuntimeRecord>,
    staged: RuntimeRecord,
    preimage: Option<RuntimeRecord>,
    cause: Option<RuntimeDependentCause>,
    dependents: Vec<RuntimeMutationEffect>,
    links: Vec<RuntimeLinkEffect>,
}
impl RuntimeMutationEffect {
    /// Pending link changes: the delta of a link mutation, or every link a
    /// delete removed, one entry per join relation.
    pub fn links(&self) -> &[RuntimeLinkEffect] {
        &self.links
    }
    /// The action the write performed.
    pub fn action(&self) -> RuntimeMutationAction {
        self.action
    }
    /// Collection of the written row.
    pub fn collection(&self) -> &RuntimeCollectionHandle {
        &self.collection
    }
    /// Why the ORM performed this dependent write; `None` for the requested row.
    pub fn cause(&self) -> Option<&RuntimeDependentCause> {
        self.cause.as_ref()
    }
    /// Pending Cascade/SetNull changes the ORM performed before the requested
    /// delete, in execution order: every SetNull update, then deletes with each
    /// row after all rows referencing it. Empty unless the request opted in.
    pub fn dependents(&self) -> &[RuntimeMutationEffect] {
        &self.dependents
    }
    /// The approved return projection only; this is what callers may release.
    pub fn record(&self) -> Option<&RuntimeRecord> {
        self.record.as_ref()
    }
    /// Authoritative staged image from the pinned transaction: key fields, written
    /// input fields and the write grant's projection. For delete it is the authorized
    /// preimage. Trusted hooks use it to stage related typed writes atomically; it is
    /// never part of a GraphQL payload.
    pub fn staged(&self) -> &RuntimeRecord {
        &self.staged
    }
    /// Authorized preimage for update and delete, read under the transaction's lock.
    pub fn preimage(&self) -> Option<&RuntimeRecord> {
        self.preimage.as_ref()
    }
}
redacted_debug!(RuntimeMutationEffect);
/// Atomic host journal hook. Invoke only through `run_runtime_before_commit`.
pub trait RuntimeMutationHook<B: RuntimeMutationBackend>: Send + Sync {
    /// Runs inside the mutation's transaction after the write and before commit. An error
    /// rolls the transaction back.
    fn before_commit<'a>(
        &'a self,
        tx: &'a mut MutationContext<'_, B>,
        pending: &'a RuntimeMutationEffect,
    ) -> BoxFuture<'a, Result<(), RuntimeMutationError>>;
}
/// Additive opt-in capability; existing third-party backends gain no required methods.
pub trait RuntimeMutationBackend: TransactionBackend + RuntimeRowDecoder {
    /// Whether this backend can run runtime mutations. `false` makes every mutation fail with
    /// `unsupported_backend`.
    const RUNTIME_MUTATIONS_SUPPORTED: bool;

    /// Whether this backend supports transactional runtime point reads.
    const RUNTIME_LOCKED_POINT_READ_SUPPORTED: bool = Self::RUNTIME_ROW_DECODING_SUPPORTED;

    #[doc(hidden)]
    fn decode_locked_point_read_value(
        row: &Self::Row,
        field: &RuntimeFieldHandle,
    ) -> Result<RuntimeValue, RuntimeRecordError> {
        Self::decode_runtime_value(row, field)
    }
}
#[cfg(feature = "sqlite")]
impl RuntimeMutationBackend for SqliteBackend {
    const RUNTIME_MUTATIONS_SUPPORTED: bool = true;
}
#[cfg(feature = "postgres")]
impl RuntimeMutationBackend for PostgresBackend {
    const RUNTIME_MUTATIONS_SUPPORTED: bool = true;
}
#[cfg(feature = "_mssql")]
impl RuntimeMutationBackend for MssqlBackend {
    const RUNTIME_MUTATIONS_SUPPORTED: bool = false;
    const RUNTIME_LOCKED_POINT_READ_SUPPORTED: bool = true;

    fn decode_locked_point_read_value(
        row: &Self::Row,
        field: &RuntimeFieldHandle,
    ) -> Result<RuntimeValue, RuntimeRecordError> {
        super::runtime_record::decode_mssql_point_read_value(row, field)
    }
}

fn collection<'a>(
    schema: &'a ValidatedRuntimeSchema,
    handle: &RuntimeCollectionHandle,
) -> Result<&'a RuntimeCollection, RuntimeMutationError> {
    if &schema.fingerprint() != handle.schema_fingerprint() {
        return Err(err(RuntimeMutationErrorCode::SchemaMismatch));
    }
    schema
        .schema()
        .collections
        .iter()
        .find(|c| &c.id == handle.id())
        .ok_or_else(|| err(RuntimeMutationErrorCode::SchemaMismatch))
}
pub(super) fn check_value(
    field: &RuntimeFieldHandle,
    value: &RuntimeValue,
    limits: RuntimeMutationLimits,
) -> Result<(), RuntimeMutationError> {
    if matches!(value, RuntimeValue::Null) {
        if !field.nullable() {
            return Err(err(RuntimeMutationErrorCode::InvalidInput));
        }
    } else if value.kind() != Some(field.value_kind()) {
        return Err(err(RuntimeMutationErrorCode::InvalidInput));
    }
    if let RuntimeValue::Json(value) = value {
        let mut stack = vec![(value, 1usize)];
        while let Some((node, depth)) = stack.pop() {
            if depth > limits.max_json_depth {
                return Err(err(RuntimeMutationErrorCode::LimitExceeded));
            }
            match node {
                serde_json::Value::Array(a) => stack.extend(a.iter().map(|v| (v, depth + 1))),
                serde_json::Value::Object(o) => stack.extend(o.values().map(|v| (v, depth + 1))),
                _ => {}
            }
        }
    }
    let bytes =
        serde_json::to_vec(value).map_err(|_| err(RuntimeMutationErrorCode::InvalidInput))?;
    if bytes.len() > limits.max_value_bytes {
        return Err(err(RuntimeMutationErrorCode::LimitExceeded));
    }
    Ok(())
}
fn checked_key_fields(
    schema: &ValidatedRuntimeSchema,
    handle: &RuntimeCollectionHandle,
    fields: &[(RuntimeFieldHandle, RuntimeValue)],
) -> Result<Vec<(RuntimeFieldHandle, RuntimeValue)>, RuntimeMutationError> {
    let c = collection(schema, handle)?;
    if fields.len() != c.primary_key.len() {
        return Err(err(RuntimeMutationErrorCode::InvalidInput));
    }
    let mut ordered = Vec::with_capacity(fields.len());
    for id in &c.primary_key {
        let expected = schema.resolve_field(handle, id)?;
        let matches = fields
            .iter()
            .filter(|(f, _)| f == &expected)
            .collect::<Vec<_>>();
        if matches.len() != 1 {
            return Err(err(RuntimeMutationErrorCode::InvalidInput));
        }
        check_value(&expected, &matches[0].1, RuntimeMutationLimits::default())?;
        ordered.push(matches[0].clone());
    }
    Ok(ordered)
}

impl ValidatedRuntimeSchema {
    /// Validate all primary-key members, preserving declared order.
    pub fn runtime_key(
        &self,
        handle: &RuntimeCollectionHandle,
        fields: &[(RuntimeFieldHandle, RuntimeValue)],
    ) -> Result<RuntimeKey, RuntimeMutationError> {
        let ordered = checked_key_fields(self, handle, fields)?;
        Ok(RuntimeKey {
            schema: Arc::new(self.clone()),
            collection: handle.clone(),
            fields: ordered,
        })
    }
    /// Create input: omitted defaults/generators are evaluated at write time.
    pub fn runtime_create_request(
        &self,
        collection: &RuntimeCollectionHandle,
        fields: &[(RuntimeFieldHandle, RuntimeValue)],
        returning: Option<RuntimeProjection>,
        limits: RuntimeMutationLimits,
    ) -> Result<RuntimeMutationRequest, RuntimeMutationError> {
        self.mutation_request(
            collection,
            RuntimeMutationAction::Create,
            fields,
            None,
            None,
            returning,
            limits,
        )
    }
    /// Patch input: omitted fields remain unchanged; keys are immutable.
    pub fn runtime_update_request(
        &self,
        key: RuntimeKey,
        fields: &[(RuntimeFieldHandle, RuntimeValue)],
        expected: Option<RuntimePredicate>,
        returning: Option<RuntimeProjection>,
        limits: RuntimeMutationLimits,
    ) -> Result<RuntimeMutationRequest, RuntimeMutationError> {
        let collection = key.collection.clone();
        self.mutation_request(
            &collection,
            RuntimeMutationAction::Update,
            fields,
            Some(key),
            expected,
            returning,
            limits,
        )
    }
    /// Delete exactly one complete key. Incoming Cascade/SetNull foreign keys are
    /// rejected at execution unless the request opts in through
    /// [`RuntimeMutationRequest::with_dependent_changes`].
    pub fn runtime_delete_request(
        &self,
        key: RuntimeKey,
        expected: Option<RuntimePredicate>,
        returning: Option<RuntimeProjection>,
        limits: RuntimeMutationLimits,
    ) -> Result<RuntimeMutationRequest, RuntimeMutationError> {
        let collection = key.collection.clone();
        self.mutation_request(
            &collection,
            RuntimeMutationAction::Delete,
            &[],
            Some(key),
            expected,
            returning,
            limits,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn mutation_request(
        &self,
        handle: &RuntimeCollectionHandle,
        action: RuntimeMutationAction,
        fields: &[(RuntimeFieldHandle, RuntimeValue)],
        key: Option<RuntimeKey>,
        expected: Option<RuntimePredicate>,
        returning: Option<RuntimeProjection>,
        limits: RuntimeMutationLimits,
    ) -> Result<RuntimeMutationRequest, RuntimeMutationError> {
        let c = collection(self, handle)?;
        if c.append_only && action != RuntimeMutationAction::Create {
            return Err(err(RuntimeMutationErrorCode::AppendOnly));
        }
        if fields.len() > limits.max_input_fields || c.primary_key.len() > limits.max_key_fields {
            return Err(err(RuntimeMutationErrorCode::LimitExceeded));
        }
        if action == RuntimeMutationAction::Update && fields.is_empty() {
            return Err(err(RuntimeMutationErrorCode::InvalidInput));
        }
        if key
            .as_ref()
            .is_some_and(|k| k.schema.fingerprint() != self.fingerprint())
            || expected
                .as_ref()
                .is_some_and(|p| !p.belongs_to(&self.fingerprint(), &c.id))
        {
            return Err(err(RuntimeMutationErrorCode::SchemaMismatch));
        }
        if let Some(p) = &returning {
            self.resolve_projection(handle, p.fields())?;
        }
        if returning
            .as_ref()
            .is_some_and(|p| p.fields().len() > limits.query.max_projection_fields)
        {
            return Err(err(RuntimeMutationErrorCode::LimitExceeded));
        }
        if let Some(p) = &expected {
            p.check_mutation_limits(limits)?;
        }
        let mut seen = BTreeSet::new();
        for (field, value) in fields {
            if self.resolve_field(handle, field.id())? != *field {
                return Err(err(RuntimeMutationErrorCode::SchemaMismatch));
            }
            if !seen.insert(field.id()) {
                return Err(err(RuntimeMutationErrorCode::InvalidInput));
            }
            let definition = c
                .fields
                .iter()
                .find(|f| &f.id == field.id())
                .ok_or_else(|| err(RuntimeMutationErrorCode::InvalidInput))?;
            // Actor stamps are decided once the write grant is known
            // (`RuntimeWriteGrant::with_actor_assignment`), before any SQL write.
            if c.node_identity
                .as_ref()
                .is_some_and(|node| node.version_field == definition.id)
            {
                return Err(err(RuntimeMutationErrorCode::FieldDenied));
            }
            if (!definition.is_client_writable() && definition.auto_actor.is_none())
                || (action != RuntimeMutationAction::Create && c.primary_key.contains(field.id()))
            {
                return Err(err(RuntimeMutationErrorCode::FieldDenied));
            }
            check_value(field, value, limits)?;
            // A deserialized or previously stored date-time may be out of range;
            // it can be read and compared, but is never written again.
            if let RuntimeValue::DateTime(value) = value
                && !value.is_portable()
            {
                return Err(err(RuntimeMutationErrorCode::InvalidInput));
            }
        }
        let input_size = fields.iter().try_fold(0usize, |size, (_, value)| {
            let bytes = serde_json::to_vec(value)
                .map_err(|_| err(RuntimeMutationErrorCode::InvalidInput))?;
            size.checked_add(bytes.len())
                .filter(|size| *size <= limits.max_record_bytes)
                .ok_or_else(|| err(RuntimeMutationErrorCode::LimitExceeded))
        })?;
        let _ = input_size;
        if let Some(key) = &key {
            for (f, v) in &key.fields {
                check_value(f, v, limits)?;
            }
        }
        for field in &c.fields {
            if field.generated && field.value_kind != RuntimeValueKind::Uuid {
                return Err(err(RuntimeMutationErrorCode::UnsupportedGeneration));
            }
            if action == RuntimeMutationAction::Create
                && !seen.contains(&field.id)
                && !field.generated
                && !c
                    .node_identity
                    .as_ref()
                    .is_some_and(|node| node.version_field == field.id)
                && field.effective_default().is_none()
                && !field.nullable
            {
                return Err(err(RuntimeMutationErrorCode::MissingRequired));
            }
        }
        Ok(RuntimeMutationRequest {
            schema: Arc::new(self.clone()),
            collection: handle.clone(),
            action,
            fields: fields.to_vec(),
            key,
            expected,
            returning,
            limits,
            dependents: None,
            cause: None,
            links: None,
            attached: Vec::new(),
            link_parent: None,
            max_delete_links: RUNTIME_DEFAULT_MAX_DELETE_LINKS,
        })
    }
}

/// Actor-stamped fields of `c` that a create request does not supply.
fn stamped_actor_fields(
    request: &RuntimeMutationRequest,
    c: &RuntimeCollection,
) -> Result<Vec<RuntimeFieldHandle>, RuntimeMutationError> {
    c.fields
        .iter()
        .filter(|f| f.auto_actor.is_some())
        .filter(|f| {
            !request
                .fields
                .iter()
                .any(|(supplied, _)| supplied.id() == &f.id)
        })
        .map(|f| Ok(request.schema.resolve_field(&request.collection, &f.id)?))
        .collect()
}
fn bind_value(
    backend: DatabaseBackend,
    field: &RuntimeFieldHandle,
    value: &RuntimeValue,
    values: &mut Vec<SqlValue>,
) -> String {
    if let Some(value) = value_bind(backend, value) {
        values.push(value);
        placeholder(backend, values.len(), field.value_kind())
    } else {
        "NULL".into()
    }
}
pub(super) fn key_sql(
    backend: DatabaseBackend,
    fields: &[(RuntimeFieldHandle, RuntimeValue)],
    values: &mut Vec<SqlValue>,
) -> String {
    fields
        .iter()
        .map(|(f, v)| {
            let column = backend.quote_identifier(f.physical_column());
            let bind = bind_value(backend, f, v, values);
            if backend == DatabaseBackend::Mssql && f.value_kind() == RuntimeValueKind::String {
                format!(
                    "({column} = {bind} AND {})",
                    super::runtime_query::mssql_runtime_text_comparison(
                        &column,
                        &bind,
                        RuntimeScalarOperator::Eq,
                    )
                )
            } else {
                format!("{column} = {bind}")
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}
fn columns(backend: DatabaseBackend, projection: &RuntimeProjection) -> String {
    projection
        .fields()
        .iter()
        .map(|f| backend.quote_identifier(f.physical_column()))
        .collect::<Vec<_>>()
        .join(", ")
}
/// Authorized, locked state of one write between its checks and its DML.
pub(super) struct PreparedRuntimeWrite {
    grant: RuntimeWriteGrant,
    projection: RuntimeProjection,
    keys_projection: RuntimeProjection,
    key_fields: Vec<RuntimeFieldHandle>,
    preimage: Option<RuntimeRecord>,
}
fn bounded_record(
    record: &RuntimeRecord,
    projection: &RuntimeProjection,
    limits: RuntimeMutationLimits,
) -> Result<(), RuntimeMutationError> {
    for field in projection.fields() {
        match record.state(field)? {
            RuntimeFieldState::Null => check_value(field, &RuntimeValue::Null, limits)?,
            RuntimeFieldState::Value(value) => check_value(field, value, limits)?,
            RuntimeFieldState::Unloaded => {
                return Err(err(RuntimeMutationErrorCode::DatabaseFailed));
            }
        }
    }
    if record.to_json()?.len() > limits.max_record_bytes {
        return Err(err(RuntimeMutationErrorCode::LimitExceeded));
    }
    Ok(())
}
impl<B: RuntimeMutationBackend> MutationContext<'_, B> {
    /// Execute pending schema-bound work. Any error or cancellation poisons this transaction.
    ///
    /// The host must pin the physical environment and complete policy revision under its
    /// schema/DDL fence. A successful effect remains uncommitted until the outer runner returns.
    pub async fn mutate_runtime(
        &mut self,
        environment: &RuntimeMutationEnvironment,
        request: &RuntimeMutationRequest,
        authority: &dyn RuntimeWriteAuthority<B>,
    ) -> Result<RuntimeMutationEffect, RuntimeMutationError> {
        let guard = self.runtime_state.enter(); // first poll, before all awaits and validation
        let result = self
            .mutate_runtime_inner(environment, request, authority)
            .await?;
        guard.complete();
        Ok(result)
    }
    /// Execute an atomic journal hook with cancellation poisoning, even after successful DML.
    pub async fn run_runtime_before_commit(
        &mut self,
        hook: &dyn RuntimeMutationHook<B>,
        pending: &RuntimeMutationEffect,
    ) -> Result<(), RuntimeMutationError> {
        let guard = self.runtime_state.enter();
        if !B::RUNTIME_MUTATIONS_SUPPORTED {
            return Err(err(RuntimeMutationErrorCode::UnsupportedBackend));
        }
        if self.transaction_mode() != TransactionMode::StateMachine {
            return Err(err(RuntimeMutationErrorCode::InvalidInput));
        }
        hook.before_commit(self, pending).await?;
        guard.complete();
        Ok(())
    }
    async fn runtime_select(
        &mut self,
        request: &RuntimeMutationRequest,
        projection: &RuntimeProjection,
        key: &[(RuntimeFieldHandle, RuntimeValue)],
        predicate: Option<&RuntimePredicate>,
        lock: bool,
    ) -> Result<Option<RuntimeRecord>, RuntimeMutationError> {
        let mut values = Vec::new();
        let mut condition = key_sql(B::DIALECT, key, &mut values);
        if let Some(predicate) = predicate {
            condition = format!(
                "({condition}) AND ({})",
                predicate.render(B::DIALECT, &mut values)
            );
        }
        if values.len() > request.limits.query.max_bind_parameters {
            return Err(err(RuntimeMutationErrorCode::LimitExceeded));
        }
        let sql = format!(
            "SELECT {} FROM {} WHERE {} LIMIT 2{}",
            columns(B::DIALECT, projection),
            B::DIALECT.quote_identifier(request.collection.physical_table()),
            condition,
            if lock && B::DIALECT == DatabaseBackend::Postgres {
                " FOR UPDATE"
            } else {
                ""
            }
        );
        let rows = self
            .fetch_rows(&sql, &values)
            .await
            .map_err(database_error::<B>)?;
        if rows.len() > 1 {
            return Err(err(RuntimeMutationErrorCode::DatabaseFailed));
        }
        rows.first()
            .map(|row| {
                let record = projection.decode_row::<B>(row)?;
                bounded_record(&record, projection, request.limits)?;
                Ok(record)
            })
            .transpose()
    }
    async fn mutate_runtime_inner(
        &mut self,
        environment: &RuntimeMutationEnvironment,
        request: &RuntimeMutationRequest,
        authority: &dyn RuntimeWriteAuthority<B>,
    ) -> Result<RuntimeMutationEffect, RuntimeMutationError> {
        let prepared = self
            .prepare_runtime_write(environment, request, authority)
            .await?;
        if request.dependents.is_none() {
            return self
                .execute_runtime_write(environment, request, authority, prepared)
                .await;
        }
        let dependents = self
            .prepare_runtime_dependents(environment, request, authority)
            .await?;
        let mut effects = Vec::with_capacity(dependents.len());
        for (dependent, prepared) in dependents {
            effects.push(
                self.execute_runtime_write(environment, &dependent, authority, prepared)
                    .await?,
            );
        }
        let mut effect = self
            .execute_runtime_write(environment, request, authority, prepared)
            .await?;
        effect.dependents = effects;
        Ok(effect)
    }
    /// Validate, authorize the intent and lock/authorize the preimage. No writes.
    pub(super) async fn prepare_runtime_write(
        &mut self,
        environment: &RuntimeMutationEnvironment,
        request: &RuntimeMutationRequest,
        authority: &dyn RuntimeWriteAuthority<B>,
    ) -> Result<PreparedRuntimeWrite, RuntimeMutationError> {
        use RuntimeMutationErrorCode as E;
        if !B::RUNTIME_MUTATIONS_SUPPORTED
            || B::READ_ONLY
            || !B::RUNTIME_ROW_DECODING_SUPPORTED
            || !matches!(
                B::DIALECT,
                DatabaseBackend::Sqlite | DatabaseBackend::Postgres
            )
        {
            return Err(err(E::UnsupportedBackend));
        }
        if self.transaction_mode() != TransactionMode::StateMachine {
            return Err(err(E::InvalidInput));
        }
        if environment.schema().fingerprint() != request.schema.fingerprint()
            || environment.backend() != B::DIALECT
        {
            return Err(err(E::SchemaMismatch));
        }
        let c = collection(&request.schema, &request.collection)?;
        // Without an explicit opt-in the database must never change a row the host
        // did not see, so any incoming modifying action refuses the delete.
        // Links of the schema's own join tables are removed explicitly below.
        if request.action == RuntimeMutationAction::Delete
            && request.dependents.is_none()
            && request.cause.is_none()
            && environment
                .incoming_dependencies(&c.physical_table)
                .iter()
                .any(|d| {
                    !matches!(d.on_delete, DeletePolicy::Restrict)
                        && !links::is_link_dependency(&request.schema, d)
                })
        {
            return Err(err(E::UnsupportedCascade));
        }
        let intent = RuntimeWriteIntent { request };
        let grant = authority.authorize_intent(intent, self).await?;
        // Actor stamps are accepted at request construction only so that this
        // decision can use the grant. The ORM's own dependent SetNull updates may
        // clear an actor stamp that is also the relation key; that is the
        // referential action, not an assigned actor.
        if request.cause.is_none()
            && !grant.actor_assignment
            && request.fields.iter().any(|(f, _)| f.auto_actor().is_some())
        {
            return Err(err(E::FieldDenied));
        }
        let stamped_actors = if request.action == RuntimeMutationAction::Create {
            stamped_actor_fields(request, c)?
        } else {
            Vec::new()
        };
        if let Some(actor) = &grant.actor {
            for field in &stamped_actors {
                check_value(field, actor, request.limits)?;
            }
        }
        // Validate every host-supplied handle before selecting any protected values.
        request
            .schema
            .resolve_projection(&request.collection, grant.projection.fields())?;
        if let Some(p) = &grant.predicate {
            p.check_mutation_limits(request.limits)?;
        }
        let mut binds = request
            .fields
            .iter()
            .filter(|(_, value)| !matches!(value, RuntimeValue::Null))
            .count();
        if request.action == RuntimeMutationAction::Create {
            binds = binds.saturating_add(c.fields.iter().filter(|field| field.generated).count());
            if grant
                .actor
                .as_ref()
                .is_some_and(|actor| !matches!(actor, RuntimeValue::Null))
            {
                binds = binds.saturating_add(stamped_actors.len());
            }
        } else {
            binds = binds.saturating_add(c.primary_key.len());
            for predicate in [grant.predicate.as_ref(), request.expected.as_ref()]
                .into_iter()
                .flatten()
            {
                binds = binds.saturating_add(predicate.mutation_bind_count(B::DIALECT));
            }
        }
        binds = binds.max(
            c.primary_key.len().saturating_add(
                grant
                    .predicate
                    .as_ref()
                    .map_or(0, |predicate| predicate.mutation_bind_count(B::DIALECT)),
            ),
        );
        if binds > request.limits.query.max_bind_parameters {
            return Err(err(E::LimitExceeded));
        }
        let mut fields = grant.projection.fields().to_vec();
        let key_fields = c
            .primary_key
            .iter()
            .map(|id| request.schema.resolve_field(&request.collection, id))
            .collect::<Result<Vec<_>, _>>()?;
        fields.extend(key_fields.clone());
        // Automatic timestamps are always part of the staged image, so hooks see
        // the stamped values even when the host's grant does not project them.
        // Client output remains limited to the approved return projection.
        // Actor stamps likewise, so hooks see the stamped actor.
        for f in c
            .fields
            .iter()
            .filter(|f| f.auto_timestamp.is_some() || f.auto_actor.is_some())
        {
            fields.push(request.schema.resolve_field(&request.collection, &f.id)?);
        }
        if let Some(node) = &c.node_identity {
            fields.push(
                request
                    .schema
                    .resolve_field(&request.collection, &node.version_field)?,
            );
        }
        fields.extend(request.fields.iter().map(|(f, _)| f.clone()));
        if let Some(expected) = &request.expected {
            fields.extend(expected.referenced_fields().into_iter().cloned());
        }
        if let Some(returning) = &request.returning {
            fields.extend(returning.fields().iter().cloned());
        }
        let mut seen = BTreeSet::new();
        fields.retain(|f| seen.insert(f.id().clone()));
        if fields.len() > request.limits.query.max_projection_fields {
            return Err(err(E::LimitExceeded));
        }
        let projection = request
            .schema
            .resolve_projection(&request.collection, &fields)?;
        let keys_projection = request
            .schema
            .resolve_projection(&request.collection, &key_fields)?;
        let preimage = if let Some(key) = &request.key {
            let record = self
                .runtime_select(
                    request,
                    &projection,
                    &key.fields,
                    grant.predicate.as_ref(),
                    true,
                )
                .await?
                .ok_or_else(|| err(E::NotFound))?;
            authority
                .authorize_preimage(
                    RuntimePreimageCheck {
                        intent,
                        record: &record,
                    },
                    self,
                )
                .await
                .map_err(|error| {
                    if matches!(error.code(), E::Denied | E::FieldDenied) {
                        err(E::NotFound).with_source(error)
                    } else {
                        error
                    }
                })?;
            if let Some(expected) = &request.expected
                && self
                    .runtime_select(
                        request,
                        &keys_projection,
                        &key.fields,
                        Some(expected),
                        false,
                    )
                    .await?
                    .is_none()
            {
                return Err(err(E::Conflict));
            }
            Some(record)
        } else {
            None
        };
        Ok(PreparedRuntimeWrite {
            grant,
            projection,
            keys_projection,
            key_fields,
            preimage,
        })
    }
    /// Perform the prepared DML and authorize its result.
    async fn execute_runtime_write(
        &mut self,
        environment: &RuntimeMutationEnvironment,
        request: &RuntimeMutationRequest,
        authority: &dyn RuntimeWriteAuthority<B>,
        prepared: PreparedRuntimeWrite,
    ) -> Result<RuntimeMutationEffect, RuntimeMutationError> {
        use RuntimeMutationErrorCode as E;
        if request.links.is_some() {
            return self
                .execute_runtime_link_write(request, authority, prepared)
                .await;
        }
        let PreparedRuntimeWrite {
            grant,
            projection,
            keys_projection,
            key_fields,
            preimage,
        } = prepared;
        let c = collection(&request.schema, &request.collection)?;
        let intent = RuntimeWriteIntent { request };
        let mut links = if request.action == RuntimeMutationAction::Delete {
            self.remove_runtime_links(request, authority).await?
        } else {
            Vec::new()
        };
        let mut values = Vec::new();
        let table = B::DIALECT.quote_identifier(&c.physical_table);
        let sql = match request.action {
            RuntimeMutationAction::Create => {
                let mut entries = request.fields.clone();
                if let Some(node) = &c.node_identity {
                    entries.push((
                        request
                            .schema
                            .resolve_field(&request.collection, &node.version_field)?,
                        RuntimeValue::Integer(1),
                    ));
                }
                for field in c.fields.iter().filter(|f| f.generated) {
                    entries.push((
                        request
                            .schema
                            .resolve_field(&request.collection, &field.id)?,
                        RuntimeValue::Uuid(uuid::Uuid::new_v4()),
                    ));
                }
                // Actor stamps the request does not supply get the grant's actor, or
                // NULL, explicitly; their columns have no default.
                let actor = grant.actor.clone().unwrap_or(RuntimeValue::Null);
                for field in stamped_actor_fields(request, c)? {
                    entries.push((field, actor.clone()));
                }
                // Automatic timestamps are written explicitly from the database clock,
                // so the insert never depends on the column default.
                let now = super::runtime_migration::runtime_datetime_now_sql(B::DIALECT);
                let stamped = c
                    .fields
                    .iter()
                    .filter(|f| f.auto_timestamp.is_some())
                    .map(|f| B::DIALECT.quote_identifier(&f.physical_column))
                    .collect::<Vec<_>>();
                if entries.is_empty() && stamped.is_empty() {
                    format!("INSERT INTO {table} DEFAULT VALUES")
                } else {
                    let names = entries
                        .iter()
                        .map(|(f, _)| B::DIALECT.quote_identifier(f.physical_column()))
                        .chain(stamped.iter().cloned())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let binds = entries
                        .iter()
                        .map(|(f, v)| bind_value(B::DIALECT, f, v, &mut values))
                        .chain(stamped.iter().map(|_| now.to_owned()))
                        .collect::<Vec<_>>()
                        .join(", ");
                    format!("INSERT INTO {table} ({names}) VALUES ({binds})")
                }
            }
            RuntimeMutationAction::Update | RuntimeMutationAction::Delete => {
                let assignments = request
                    .fields
                    .iter()
                    .map(|(f, v)| {
                        format!(
                            "{} = {}",
                            B::DIALECT.quote_identifier(f.physical_column()),
                            bind_value(B::DIALECT, f, v, &mut values)
                        )
                    })
                    // Every row update refreshes OnCreateAndUpdate timestamps in the
                    // same statement, including dependent SetNull updates.
                    .chain(
                        c.fields
                            .iter()
                            .filter(|f| f.auto_timestamp.is_some_and(|a| a.refreshes_on_update()))
                            .map(|f| {
                                format!(
                                    "{} = {}",
                                    B::DIALECT.quote_identifier(&f.physical_column),
                                    super::runtime_migration::runtime_datetime_now_sql(B::DIALECT)
                                )
                            }),
                    )
                    .chain(c.node_identity.iter().map(|node| {
                        let field = c
                            .fields
                            .iter()
                            .find(|f| f.id == node.version_field)
                            .expect("validated version");
                        let column = B::DIALECT.quote_identifier(&field.physical_column);
                        format!("{column} = {column} + 1")
                    }))
                    .collect::<Vec<_>>()
                    .join(", ");
                let key = request.key.as_ref().ok_or_else(|| err(E::InvalidInput))?;
                let mut condition = key_sql(B::DIALECT, &key.fields, &mut values);
                if request.action == RuntimeMutationAction::Update
                    && let Some(node) = &c.node_identity
                {
                    let field = c
                        .fields
                        .iter()
                        .find(|f| f.id == node.version_field)
                        .expect("version");
                    condition = format!(
                        "({condition}) AND {} < {}",
                        B::DIALECT.quote_identifier(&field.physical_column),
                        i64::MAX
                    );
                }
                for p in [grant.predicate.as_ref(), request.expected.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    condition =
                        format!("({condition}) AND ({})", p.render(B::DIALECT, &mut values));
                }
                if request.action == RuntimeMutationAction::Update {
                    format!("UPDATE {table} SET {assignments} WHERE {condition}")
                } else {
                    format!("DELETE FROM {table} WHERE {condition}")
                }
            }
        };
        if values.len() > request.limits.query.max_bind_parameters {
            return Err(err(E::LimitExceeded));
        }
        let sql = format!("{sql} RETURNING {}", columns(B::DIALECT, &keys_projection));
        let rows = self
            .fetch_rows(&sql, &values)
            .await
            .map_err(database_error::<B>)?;
        if rows.is_empty() {
            return Err(err(E::Conflict));
        }
        if rows.len() != 1 {
            return Err(err(E::DatabaseFailed));
        }
        let actual_keys = keys_projection.decode_row::<B>(&rows[0])?;
        bounded_record(&actual_keys, &keys_projection, request.limits)?;
        let key = key_fields
            .iter()
            .map(|f| actual_keys.value(f).map(|v| (f.clone(), v.clone())))
            .collect::<Result<Vec<_>, _>>()?;
        // The search document changes in the same transaction as its row, so a
        // failed document write fails, and rolls back, the row write.
        if let Some(search) = &c.search {
            self.maintain_runtime_search_document(c, search, request.action, &key)
                .await?;
        }
        let mut result = if request.action == RuntimeMutationAction::Delete {
            preimage.as_ref().ok_or_else(|| err(E::NotFound))?.clone()
        } else {
            self.runtime_select(request, &projection, &key, grant.predicate.as_ref(), false)
                .await?
                .ok_or_else(|| err(E::Denied))?
        };
        let return_grant = authority
            .authorize_result(
                RuntimeResultCheck {
                    intent,
                    preimage: preimage.as_ref(),
                    record: &result,
                },
                self,
            )
            .await?;
        if return_grant.projection != request.returning {
            return Err(err(E::FieldDenied));
        }
        // Attached link changes of a create or update, after the row write and in the same
        // transaction, each as a complete link mutation of the written row: its own intent,
        // locked preimage, visibility, authorize_links and result checks.
        for spec in &request.attached {
            let link_request = request.attached_link_request(spec, &key);
            let prepared = self
                .prepare_runtime_write(environment, &link_request, authority)
                .await?;
            let effect = self
                .execute_runtime_link_write(&link_request, authority, prepared)
                .await?;
            links.extend(effect.links);
        }
        if c.node_identity.is_some() && !request.attached.is_empty() {
            result = self
                .runtime_select(request, &projection, &key, grant.predicate.as_ref(), false)
                .await?
                .ok_or_else(|| err(E::Denied))?;
            if authority
                .authorize_result(
                    RuntimeResultCheck {
                        intent,
                        preimage: preimage.as_ref(),
                        record: &result,
                    },
                    self,
                )
                .await?
                .projection
                != request.returning
            {
                return Err(err(E::FieldDenied));
            }
        }
        let record = request
            .returning
            .as_ref()
            .map(|p| result.project(p))
            .transpose()?;
        Ok(RuntimeMutationEffect {
            action: request.action,
            collection: request.collection.clone(),
            record,
            staged: result,
            preimage,
            cause: request.cause.clone(),
            dependents: Vec::new(),
            links,
        })
    }
    /// Upsert or delete the search document of the written row.
    async fn maintain_runtime_search_document(
        &mut self,
        collection: &super::runtime_schema::RuntimeCollection,
        search: &super::runtime_schema::RuntimeSearch,
        action: RuntimeMutationAction,
        key: &[(RuntimeFieldHandle, RuntimeValue)],
    ) -> Result<(), RuntimeMutationError> {
        use RuntimeMutationErrorCode as E;
        let [(_, key_value)] = key else {
            return Err(err(E::DatabaseFailed));
        };
        let entity_pk = super::runtime_search::search_key_text(key_value)
            .ok_or_else(|| err(E::DatabaseFailed))?;
        if action == RuntimeMutationAction::Delete {
            return super::search::delete_search_document_for_table_on(
                self,
                &collection.physical_table,
                &entity_pk,
            )
            .await
            .map_err(database_error::<B>);
        }
        let mut values = Vec::new();
        let condition = key_sql(B::DIALECT, key, &mut values);
        let sql = format!(
            "SELECT {} FROM {} WHERE {condition}",
            super::runtime_search::source_columns_sql(B::DIALECT, collection, search),
            B::DIALECT.quote_identifier(&collection.physical_table),
        );
        let rows = self
            .fetch_rows(&sql, &values)
            .await
            .map_err(database_error::<B>)?;
        let [row] = rows.as_slice() else {
            return Err(err(E::DatabaseFailed));
        };
        let document = super::runtime_search::document_from_row::<B>(
            collection,
            search,
            row,
            entity_pk,
            super::runtime_search::search_key_json(key_value),
        )
        .map_err(database_error::<B>)?;
        super::search::upsert_search_document_for_table_on(
            self,
            &collection.physical_table,
            search.effective_language(),
            &document,
        )
        .await
        .map_err(database_error::<B>)
    }

    /// Apply a prepared link mutation and authorize its source row and managed version as the result.
    async fn execute_runtime_link_write(
        &mut self,
        request: &RuntimeMutationRequest,
        authority: &dyn RuntimeWriteAuthority<B>,
        prepared: PreparedRuntimeWrite,
    ) -> Result<RuntimeMutationEffect, RuntimeMutationError> {
        use RuntimeMutationErrorCode as E;
        let PreparedRuntimeWrite {
            grant, preimage, ..
        } = prepared;
        let intent = RuntimeWriteIntent { request };
        let link_effect = self.apply_runtime_links(request, authority).await?;
        let mut result = preimage.clone().ok_or_else(|| err(E::NotFound))?;
        let c = collection(&request.schema, &request.collection)?;
        if let Some(node) = &c.node_identity {
            let field = request
                .schema
                .resolve_field(&request.collection, &node.version_field)?;
            let mut values = Vec::new();
            let key = request.key.as_ref().ok_or_else(|| err(E::InvalidInput))?;
            let mut condition = key_sql(B::DIALECT, &key.fields, &mut values);
            if let Some(predicate) = &grant.predicate {
                condition = format!(
                    "({condition}) AND ({})",
                    predicate.render(B::DIALECT, &mut values)
                );
            }
            if values.len() > request.limits.query.max_bind_parameters {
                return Err(err(E::LimitExceeded));
            }
            let column = B::DIALECT.quote_identifier(field.physical_column());
            let sql = format!(
                "UPDATE {} SET {column} = {column} + 1 WHERE ({condition}) AND {column} < {} RETURNING {column}",
                B::DIALECT.quote_identifier(&c.physical_table),
                i64::MAX
            );
            if self
                .fetch_rows(&sql, &values)
                .await
                .map_err(database_error::<B>)?
                .len()
                != 1
            {
                return Err(err(E::Conflict));
            }
            let projection = request.schema.resolve_projection(
                &request.collection,
                &result
                    .loaded_fields()
                    .map(|id| request.schema.resolve_field(&request.collection, id))
                    .collect::<Result<Vec<_>, _>>()?,
            )?;
            result = self
                .runtime_select(
                    request,
                    &projection,
                    &key.fields,
                    grant.predicate.as_ref(),
                    false,
                )
                .await?
                .ok_or_else(|| err(E::NotFound))?;
        }
        let return_grant = authority
            .authorize_result(
                RuntimeResultCheck {
                    intent,
                    preimage: preimage.as_ref(),
                    record: &result,
                },
                self,
            )
            .await?;
        if return_grant.projection != request.returning {
            return Err(err(E::FieldDenied));
        }
        Ok(RuntimeMutationEffect {
            action: request.action,
            record: request
                .returning
                .as_ref()
                .map(|p| result.project(p))
                .transpose()?,
            staged: result,
            collection: request.collection.clone(),
            preimage,
            cause: request.cause.clone(),
            dependents: Vec::new(),
            links: vec![link_effect],
        })
    }
}
