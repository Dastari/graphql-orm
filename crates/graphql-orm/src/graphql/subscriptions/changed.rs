//! Runtime for derive-generated Changed subscriptions.

use super::{
    ChangedPayload, ChangedWhereField, ChangedWhereInput, SubscriptionEvent,
    admit_generated_operation, admit_subscription_keys, authority_check_end,
    authority_recheck_delay, authorize_subscription_fields, authorize_subscription_key_fields,
    authorize_subscription_keys, authorize_subscription_row, changed_where::ChangedWhere,
    continuity_events, lag_end, replay, source_closed, validate_subscription_selection,
    watch_subscription_authority,
};
use crate::db::{Database, request_entity_database};
use crate::graphql::{
    assurance::enforce_resolver_assurance,
    errors::{OrmErrorCode, OrmPublicError, buffered_errors, graphql_error_from_callback},
    input_validation::require_generated_input_validation,
    loaders::{RelationKey, relation_authorization_error},
    orm::{
        BackupValueKind, ChangeAction, ChangeKind, ColumnDef, DatabaseBackend, Entity,
        EntityAccessKind, EntityAccessSurface, FromSqlRow, GraphqlOperationKind, OrmBackend,
        SqlDialect, SqlValue, SubscriptionFilterInput,
    },
};
use async_graphql::{Context, OutputType, Result};
use futures::{
    StreamExt,
    future::BoxFuture,
    stream::{self, BoxStream},
};
use std::sync::Arc;

/// Borrowed event metadata used to verify the generated emission witness.
#[doc(hidden)]
pub struct ChangedEventView<'a, R> {
    pub action: ChangeAction,
    pub kind: ChangeKind,
    pub source_entity: Option<&'a str>,
    pub source_id: Option<&'a str>,
    pub path: &'a [String],
    pub entity: Option<&'a R>,
}

/// Entity-specific accessors and authority for a generated Changed subscription.
///
/// The derive supplies the resolver and operation authority callbacks. They
/// are trusted host code, as is the construction of emission witnesses.
#[doc(hidden)]
pub trait ChangedSubscriptionAdapter<B: OrmBackend>: 'static {
    type Event: Clone + Send + Sync + 'static;
    type Row: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static;
    type Key: Clone + Send + Sync + 'static;
    type Payload: OutputType + 'static;

    const ENTITY_NAME: &'static str;
    const ENTITY_FIELD: &'static str;
    const KEY_ONLY_DELETES: bool;
    const REPLAY_ROOT: Option<&'static str> = None;
    const WHERE_OPERATORS: (&'static str, &'static str) = ("eq", "in");

    fn where_fields() -> &'static [ChangedWhereField<Self::Row>] {
        &[]
    }

    fn key_values(key: &Self::Key) -> Vec<SqlValue>;
    fn row_key_values(row: &Self::Row) -> Vec<SqlValue>;
    fn event_key(event: &Self::Event) -> &Self::Key;
    fn view(event: &Self::Event) -> ChangedEventView<'_, Self::Row>;
    /// Build the authorized row payload, or a key-only delete when row is absent.
    fn payload(event: &Self::Event, row: Option<Self::Row>) -> Self::Payload;

    fn with_replay_cursor(payload: Self::Payload, _cursor: String) -> Self::Payload {
        payload
    }
    fn started_payload() -> Option<Self::Payload>;
    fn authorize_resolver(ctx: &Context<'_>) -> Result<()>;
    fn authorize_operation(ctx: &Context<'_>) -> Result<()>;
}

type ChangedStream<'a, T> = BoxStream<'a, Result<ChangedPayload<T>>>;

enum Frame<T> {
    Witness(T),
    Started,
}

type Witness<E, B> = SubscriptionEvent<E, B>;
type Frames<T> = BoxStream<'static, Result<Frame<T>>>;

#[derive(Clone)]
struct Cursor<T> {
    ring: Arc<replay::ChangedReplay<T>>,
    binding: [u8; 32],
}

/// Open a generated Changed stream. The boxed boundary keeps the stream and
/// its authorization futures out of downstream resolver type checking.
#[doc(hidden)]
pub fn open_generated_changed<'a, B, E>(
    ctx: &'a Context<'_>,
    filter: Option<SubscriptionFilterInput>,
    key: Option<E::Key>,
    keys: Option<Vec<E::Key>>,
    started: bool,
) -> BoxFuture<'a, Result<ChangedStream<'a, E::Payload>>>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    open_generated_changed_after::<B, E>(ctx, filter, key, keys, started, None)
}

/// Open an opted-in Changed stream, optionally resuming from a cursor.
#[doc(hidden)]
pub fn open_generated_changed_after<'a, B, E>(
    ctx: &'a Context<'_>,
    filter: Option<SubscriptionFilterInput>,
    key: Option<E::Key>,
    keys: Option<Vec<E::Key>>,
    started: bool,
    after: Option<String>,
) -> BoxFuture<'a, Result<ChangedStream<'a, E::Payload>>>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    open_generated_changed_filtered::<B, E>(ctx, filter, key, keys, started, after, None)
}

/// Open a generated Changed stream with an optional declared scalar predicate.
#[doc(hidden)]
pub fn open_generated_changed_filtered<'a, B, E>(
    ctx: &'a Context<'_>,
    filter: Option<SubscriptionFilterInput>,
    key: Option<E::Key>,
    keys: Option<Vec<E::Key>>,
    started: bool,
    after: Option<String>,
    where_input: Option<ChangedWhereInput>,
) -> BoxFuture<'a, Result<ChangedStream<'a, E::Payload>>>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    Box::pin(async move {
        admit_generated_operation(ctx)?;
        require_generated_input_validation(ctx)?;
        E::authorize_resolver(ctx)?;
        let db = request_entity_database::<E::Row, B>(ctx)?;
        ensure_entity_access::<B, E>(db, ctx).await?;
        if filter.as_ref().is_some_and(|filter| filter.dummy.is_some()) {
            return Err(OrmPublicError::new(OrmErrorCode::InvalidInput).into_graphql_error());
        }
        validate_subscription_selection::<E::Row, B>(ctx, E::ENTITY_FIELD)?;
        let keys = admit_subscription_keys(
            db,
            key.is_some(),
            keys.map(|keys| keys.iter().map(E::key_values).collect()),
        )?;
        let (where_filter, where_binding) = if let Some(input) = where_input {
            let (eq, inclusion) = E::WHERE_OPERATORS;
            let (predicate, binding) = ChangedWhere::admit(
                input,
                E::where_fields(),
                eq,
                inclusion,
                db.subscription_key_limit(),
            )?;
            predicate.authorize_fields(db, ctx, None).await?;
            ensure_entity_access::<B, E>(db, ctx).await?;
            E::authorize_resolver(ctx)?;
            (Some(Arc::new(predicate)), Some(binding))
        } else {
            (None, None)
        };
        let actions = filter.and_then(|filter| filter.actions);
        let (frames, cursor): (_, Option<Cursor<_>>) = if let Some(root) = E::REPLAY_ROOT {
            let binding = replay::binding(
                ctx.data_opt::<crate::graphql::auth::AuthSubject>(),
                root,
                key.as_ref()
                    .map(|key| RelationKey::from_sql_values(&E::key_values(key))),
                keys.as_deref(),
                actions.as_deref(),
            );
            let binding = match where_binding {
                Some(predicate) => replay::bind_where(binding, predicate),
                None => binding,
            };
            let cursor =
                open_replay::<B, E>(db, ctx, binding, after, started, where_filter.as_deref())
                    .await?;
            (cursor.0, Some(cursor.1))
        } else {
            let receiver = db.ensure_event_sender::<Witness<E::Event, B>>().subscribe();
            (
                stream::iter(started.then_some(Ok(Frame::Started)))
                    .chain(continuity_events(receiver).map(|item| item.map(Frame::Witness)))
                    .boxed(),
                None,
            )
        };

        let tick_where_filter = where_filter.clone();
        let events = frames.filter_map(move |result| {
            let key = key.clone();
            let keys = keys.clone();
            let actions = actions.clone();
            let cursor = cursor.clone();
            let where_filter = where_filter.clone();
            async move {
                let witness = match result {
                    Ok(Frame::Witness(witness)) => witness,
                    Ok(Frame::Started) => {
                        return ChangedPayload::prepare(E::started_payload()?, ctx)
                            .await
                            .map(Ok);
                    }
                    Err(error) => return Some(Err(error)),
                };
                let filter = EventFilter {
                    key: key.as_ref(),
                    keys: keys.as_deref(),
                    actions: actions.as_deref(),
                    where_filter: where_filter.as_deref(),
                };
                filter_event::<B, E>(db, ctx, witness, &filter, cursor.as_ref()).await
            }
        });
        let events = watch_subscription_authority(
            events,
            db.subscription_authority_recheck_interval(),
            move || {
                let where_filter = tick_where_filter.clone();
                async move { check_stream_authority::<B, E>(db, ctx, where_filter.as_deref()).await }
            },
        );
        Ok(events.boxed())
    })
}

async fn open_replay<B, E>(
    db: &Database<B>,
    ctx: &Context<'_>,
    binding: [u8; 32],
    after: Option<String>,
    started: bool,
    where_filter: Option<&ChangedWhere<E::Row>>,
) -> Result<(Frames<Witness<E::Event, B>>, Cursor<Witness<E::Event, B>>)>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    let (ring, mut sender) = db.changed_replay::<Witness<E::Event, B>>();
    let after = if let Some(token) = after {
        let position = ring
            .open(&token, &binding)
            .filter(|position| !ring.expired(*position))
            .ok_or_else(replay::reset)?;
        drop(sender);

        // Defer both successful and capacity-evicted resumptions. An early
        // successful replay or started frame would also disclose eviction.
        tokio::time::sleep(authority_recheck_delay(
            db.subscription_authority_recheck_interval(),
        ))
        .await;
        check_stream_authority::<B, E>(db, ctx, where_filter)
            .await
            .map_err(authority_check_end)?;

        let (current, channel) = db.changed_replay();
        if !Arc::ptr_eq(&current, &ring) {
            return Err(replay::reset());
        }
        sender = channel;
        Some(position)
    } else {
        None
    };
    let (receiver, last) = ring.subscribe(&sender, after).ok_or_else(|| {
        if after.is_some() {
            replay::reset()
        } else {
            source_closed()
        }
    })?;
    let replay = stream::unfold(after.and_then(|pos| pos.sequence.checked_add(1)), {
        let ring = ring.clone();
        move |next| {
            let ring = ring.clone();
            async move {
                let next = next.filter(|&next| next <= last)?;
                match ring.get(next) {
                    Some(witness) => Some((Ok(Frame::Witness(witness)), next.checked_add(1))),
                    None => Some((Err(lag_end()), None)),
                }
            }
        }
    });
    let mut expected = last.checked_add(1);
    let live = continuity_events(receiver).map({
        let ring = ring.clone();
        move |item| {
            let witness = item?;
            let position = witness.replay_position.ok_or_else(lag_end)?;
            // Check continuity before filtering, including events this subscriber cannot read.
            if !ring.is_next(position, expected) {
                return Err(lag_end());
            }
            expected = position.sequence.checked_add(1);
            Ok(Frame::Witness(witness))
        }
    });
    let frames = replay
        .chain(stream::iter(
            (started || after.is_some()).then_some(Ok(Frame::Started)),
        ))
        .chain(live)
        .boxed();
    Ok((frames, Cursor { ring, binding }))
}

async fn ensure_entity_access<B: OrmBackend, E: ChangedSubscriptionAdapter<B>>(
    db: &Database<B>,
    ctx: &Context<'_>,
) -> Result<()> {
    db.ensure_entity_access(
        Some(ctx),
        E::ENTITY_NAME,
        E::Row::metadata().read_policy,
        EntityAccessKind::Read,
        EntityAccessSurface::GraphqlSubscription,
    )
    .await
    .map_err(graphql_error_from_callback)
}

struct EventFilter<'a, Key, Row> {
    key: Option<&'a Key>,
    keys: Option<&'a std::collections::HashSet<RelationKey>>,
    actions: Option<&'a [ChangeAction]>,
    where_filter: Option<&'a ChangedWhere<Row>>,
}

async fn filter_event<B, E>(
    db: &Database<B>,
    ctx: &Context<'_>,
    witness: SubscriptionEvent<E::Event, B>,
    filter: &EventFilter<'_, E::Key, E::Row>,
    cursor: Option<&Cursor<Witness<E::Event, B>>>,
) -> Option<Result<ChangedPayload<E::Payload>>>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    // Cover all dropped events, including diagnostics from host policy checks.
    let errors_before = match buffered_errors::count(ctx) {
        Ok(count) => count,
        Err(error) => return Some(Err(error)),
    };
    let delivered = prepare_event::<B, E>(db, ctx, &witness, filter, cursor).await;
    if delivered.is_none()
        && let Err(error) = buffered_errors::truncate(ctx, errors_before)
    {
        return Some(Err(error));
    }
    delivered.map(Ok)
}

async fn prepare_event<B, E>(
    db: &Database<B>,
    ctx: &Context<'_>,
    witness: &SubscriptionEvent<E::Event, B>,
    filter: &EventFilter<'_, E::Key, E::Row>,
    cursor: Option<&Cursor<Witness<E::Event, B>>>,
) -> Option<ChangedPayload<E::Payload>>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    let event = witness.event.as_ref();
    let key_matches = RelationKey::from_sql_values(&witness.keys);
    if filter
        .key
        .is_some_and(|key| RelationKey::from_sql_values(&E::key_values(key)) != key_matches)
        || filter.keys.is_some_and(|keys| !keys.contains(&key_matches))
        || RelationKey::from_sql_values(&E::key_values(E::event_key(event))) != key_matches
    {
        return None;
    }
    let view = E::view(event);
    if filter
        .actions
        .is_some_and(|actions| !actions.contains(&view.action))
    {
        return None;
    }
    let exact_key = filter.key.is_some() || filter.keys.is_some();
    let authorize = || {
        authorize_event::<B, E>(
            db,
            ctx,
            witness,
            &view,
            &key_matches,
            exact_key,
            filter.where_filter,
        )
    };
    let matches = |row: &E::Row| {
        filter
            .where_filter
            .is_none_or(|predicate| predicate.matches(row))
    };
    let payload = |row| {
        let payload = E::payload(event, row);
        match cursor {
            Some(cursor) => {
                let token = cursor
                    .ring
                    .seal(witness.replay_position?, &cursor.binding)?;
                Some(E::with_replay_cursor(payload, token))
            }
            None => Some(payload),
        }
    };
    match authorize().await {
        Ok(row) if matches(&row) => {
            let prepared = ChangedPayload::prepare(payload(Some(row))?, ctx).await?;
            // Serialization can await host code. Recheck the entire release contract.
            let current_row = authorize()
                .await
                .map_err(relation_authorization_error)
                .ok()?;
            matches(&current_row).then_some(prepared)
        }
        Ok(_) => None,
        Err(error) => {
            let _ = relation_authorization_error(error);
            if filter.where_filter.is_some()
                || !E::KEY_ONLY_DELETES
                || !exact_key
                || !witness.trusted_delete
                || view.action != ChangeAction::Deleted
                || view.kind != ChangeKind::Direct
            {
                return None;
            }
            let authorize = || authorize_key_only::<B, E>(db, ctx);
            authorize()
                .await
                .map_err(relation_authorization_error)
                .ok()?;
            let prepared = ChangedPayload::prepare(payload(None)?, ctx).await?;
            authorize()
                .await
                .map_err(relation_authorization_error)
                .ok()?;
            Some(prepared)
        }
    }
}

async fn authorize_event<B, E>(
    db: &Database<B>,
    ctx: &Context<'_>,
    witness: &SubscriptionEvent<E::Event, B>,
    view: &ChangedEventView<'_, E::Row>,
    key: &RelationKey,
    exact_key: bool,
    where_filter: Option<&ChangedWhere<E::Row>>,
) -> Result<E::Row>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    let authorize_provenance = || {
        witness.admitted_parent(
            db,
            ctx,
            view.source_entity,
            view.source_id,
            view.path,
            view.kind == ChangeKind::Propagated,
        )
    };
    E::authorize_resolver(ctx)?;
    let parent = authorize_provenance().await?;
    // A snapshot-free direct delete must never release a replacement row.
    if witness.trusted_delete && view.entity.is_none() {
        return Err(OrmPublicError::forbidden().into_graphql_error());
    }
    if witness.trusted_delete
        && view
            .entity
            .is_some_and(|entity| RelationKey::from_sql_values(&E::row_key_values(entity)) != *key)
    {
        return Err(OrmPublicError::forbidden().into_graphql_error());
    }
    let preimage = if witness.trusted_delete && view.action == ChangeAction::Deleted {
        view.entity
    } else {
        None
    };
    // Keep the global PK visibility and uniqueness guard, even when
    // a relation predicate would hide another row at that key.
    let global = authorize_subscription_row::<E::Row, B>(db, ctx, &witness.keys, preimage)
        .await?
        .ok_or_else(|| OrmPublicError::forbidden().into_graphql_error())?;
    // The final hidden hop applied global AND relation visibility, the
    // whole tuple, conditions and both callbacks to this exact image.
    // Use it for selection, Where and serialization on both passes.
    let row = match parent {
        Some(parent) => *parent
            .downcast::<E::Row>()
            .map_err(|_| OrmPublicError::forbidden().into_graphql_error())?,
        None => global,
    };
    if exact_key {
        authorize_subscription_keys::<E::Row, B>(db, ctx, &row).await?;
    }
    authorize_subscription_fields(db, ctx, &row, E::ENTITY_FIELD).await?;
    if let Some(predicate) = where_filter {
        predicate.authorize_fields(db, ctx, None).await?;
        predicate.authorize_fields(db, ctx, Some(&row)).await?;
    }
    // Query and field-policy awaits must not outlive current authority.
    ensure_entity_access::<B, E>(db, ctx).await?;
    E::authorize_resolver(ctx)?;
    authorize_provenance().await?;
    E::authorize_operation(ctx)?;
    Ok(row)
}

async fn authorize_key_only<B, E>(db: &Database<B>, ctx: &Context<'_>) -> Result<()>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    E::authorize_resolver(ctx)?;
    ensure_entity_access::<B, E>(db, ctx).await?;
    authorize_subscription_key_fields::<E::Row, B>(db, ctx).await?;
    E::authorize_operation(ctx)
}

async fn check_stream_authority<B, E>(
    db: &Database<B>,
    ctx: &Context<'_>,
    where_filter: Option<&ChangedWhere<E::Row>>,
) -> Result<()>
where
    B: OrmBackend,
    E: ChangedSubscriptionAdapter<B>,
{
    let result = async {
        E::authorize_operation(ctx)?;
        enforce_resolver_assurance(ctx, GraphqlOperationKind::Subscription)?;
        if !db
            .can_access_entity(
                Some(ctx),
                E::ENTITY_NAME,
                E::Row::metadata().read_policy,
                EntityAccessKind::Read,
                EntityAccessSurface::GraphqlSubscription,
            )
            .await?
        {
            return Err(OrmPublicError::forbidden().into_graphql_error());
        }
        if let Some(predicate) = where_filter {
            predicate.authorize_fields(db, ctx, None).await?;
        }
        // Current principal, scopes and assurance must survive the policy await.
        E::authorize_operation(ctx)?;
        enforce_resolver_assurance(ctx, GraphqlOperationKind::Subscription)
    }
    .await;
    if result.is_err() {
        // The timer can preempt event preparation. Discard its private diagnostics.
        buffered_errors::clear(ctx);
    }
    result
}

/// Static literal compared by a conditional upward propagation predicate.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PropagationConditionValue {
    String(&'static str),
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl PropagationConditionValue {
    /// Compare a runtime scalar value against this static condition literal.
    #[doc(hidden)]
    pub fn matches_sql_value(self, actual: &SqlValue) -> bool {
        match (self, actual) {
            (Self::String(expected), SqlValue::String(actual)) => actual == expected,
            (Self::Int(expected), SqlValue::Int(actual)) => *actual == expected,
            (Self::Float(expected), SqlValue::Float(actual)) => *actual == expected,
            (Self::Bool(expected), SqlValue::Bool(actual)) => *actual == expected,
            _ => false,
        }
    }

    pub(super) fn matches_logical_type(self, logical_type: BackupValueKind) -> bool {
        matches!(
            (self, logical_type),
            (Self::String(_), BackupValueKind::String)
                | (Self::Int(_), BackupValueKind::Integer)
                | (Self::Float(_), BackupValueKind::Float)
                | (Self::Bool(_), BackupValueKind::Bool)
        )
    }

    pub(super) fn to_sql_value_for_column<T: Entity, B: OrmBackend>(
        self,
        column: &ColumnDef,
    ) -> SqlValue {
        let value = match self {
            Self::String(value) => SqlValue::String(value.to_owned()),
            Self::Int(value) => SqlValue::Int(value),
            Self::Float(value) => SqlValue::Float(value),
            Self::Bool(value) => SqlValue::Bool(value),
        };
        if B::DIALECT == DatabaseBackend::Mssql
            && let Some(sql_type) = crate::graphql::orm::mssql_parameter_type::<T>(column.name)
        {
            value.with_mssql_type(sql_type)
        } else {
            value
        }
    }
}

/// Static column-equality predicate retained by conditional propagation witnesses.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PropagationCondition {
    /// Rust field name for `source_condition`, or normalized physical column name for `target_condition`.
    pub member: &'static str,
    /// Expected scalar literal.
    pub value: PropagationConditionValue,
}

/// Extract a scalar field value for runtime `source_condition` evaluation.
///
/// Missing (`None`) or out-of-range values return `None` and fail closed.
#[doc(hidden)]
pub trait ToPropagationSqlValue {
    fn to_propagation_sql_value(&self) -> Option<SqlValue>;
}

impl ToPropagationSqlValue for String {
    fn to_propagation_sql_value(&self) -> Option<SqlValue> {
        Some(SqlValue::String(self.clone()))
    }
}

impl ToPropagationSqlValue for bool {
    fn to_propagation_sql_value(&self) -> Option<SqlValue> {
        Some(SqlValue::Bool(*self))
    }
}

impl ToPropagationSqlValue for f32 {
    fn to_propagation_sql_value(&self) -> Option<SqlValue> {
        Some(SqlValue::Float(f64::from(*self)))
    }
}

impl ToPropagationSqlValue for f64 {
    fn to_propagation_sql_value(&self) -> Option<SqlValue> {
        Some(SqlValue::Float(*self))
    }
}

macro_rules! impl_propagation_int_sql_value {
    ($($ty:ty),* $(,)?) => {
        $(impl ToPropagationSqlValue for $ty {
            fn to_propagation_sql_value(&self) -> Option<SqlValue> {
                i64::try_from(*self).ok().map(SqlValue::Int)
            }
        })*
    };
}

impl_propagation_int_sql_value!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl<T: ToPropagationSqlValue> ToPropagationSqlValue for Option<T> {
    fn to_propagation_sql_value(&self) -> Option<SqlValue> {
        self.as_ref()
            .and_then(ToPropagationSqlValue::to_propagation_sql_value)
    }
}

fn unquote_column_identity(dialect: DatabaseBackend, name: &str) -> std::borrow::Cow<'_, str> {
    if name.len() >= 2 {
        if name.starts_with('"') && name.ends_with('"') {
            return std::borrow::Cow::Owned(name[1..name.len() - 1].replace("\"\"", "\""));
        }
        if dialect != DatabaseBackend::Postgres && name.starts_with('[') && name.ends_with(']') {
            return std::borrow::Cow::Owned(name[1..name.len() - 1].replace("]]", "]"));
        }
        if dialect == DatabaseBackend::Sqlite && name.starts_with('`') && name.ends_with('`') {
            return std::borrow::Cow::Owned(name[1..name.len() - 1].replace("``", "`"));
        }
    }
    std::borrow::Cow::Borrowed(name)
}

fn find_source_column<S: Entity>(member: &str) -> Option<&'static ColumnDef> {
    S::columns()
        .iter()
        .find(|column| !column.api_name.is_empty() && column.rust_name == member)
}

fn find_target_condition_column<T: Entity, B: OrmBackend>(
    member: &str,
) -> Option<&'static ColumnDef> {
    let target_identity = unquote_column_identity(B::DIALECT, member);
    T::columns().iter().find(|column| {
        if column.api_name.is_empty() {
            return false;
        }
        let col_identity = unquote_column_identity(B::DIALECT, column.name);
        if B::DIALECT == DatabaseBackend::Postgres {
            col_identity.as_ref() == target_identity.as_ref()
        } else {
            col_identity.eq_ignore_ascii_case(target_identity.as_ref())
        }
    })
}

fn find_target_join_column<T: Entity, B: OrmBackend>(member: &str) -> Option<&'static ColumnDef> {
    T::columns()
        .iter()
        .find(|column| !column.api_name.is_empty() && column.rust_name == member)
        .or_else(|| find_target_condition_column::<T, B>(member))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_delete_target_conditional<'a, 'ctx, S, T, B>(
    db: &'a Database<B>,
    ctx: &'a Context<'ctx>,
    keys: &'a [SqlValue],
    _: &'a [SqlValue],
    _: &'static str,
    _: &'static str,
    source_condition: Option<PropagationCondition>,
    target_condition: Option<PropagationCondition>,
) -> BoxFuture<'a, Result<()>>
where
    B: OrmBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let denied = || OrmPublicError::forbidden().into_graphql_error();
        if let Some(condition) = source_condition {
            let source_col = find_source_column::<S>(condition.member).ok_or_else(denied)?;
            if !condition
                .value
                .matches_logical_type(source_col.logical_type)
            {
                return Err(denied());
            }
            super::check_field::<S, B>(db, ctx, None, source_col.api_name).await?;
        }
        check_delete_target::<T, B>(db, ctx, keys, &[], "", "", None, target_condition).await
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_delete_target<'a, 'ctx, T, B>(
    db: &'a Database<B>,
    ctx: &'a Context<'ctx>,
    keys: &'a [SqlValue],
    _: &'a [SqlValue],
    _: &'static str,
    _: &'static str,
    _: Option<PropagationCondition>,
    target_condition: Option<PropagationCondition>,
) -> BoxFuture<'a, Result<()>>
where
    B: OrmBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let denied = || OrmPublicError::forbidden().into_graphql_error();
        let (target_link, target_condition_field) = match target_condition {
            Some(condition) => {
                let col =
                    find_target_condition_column::<T, B>(condition.member).ok_or_else(denied)?;
                if !condition.value.matches_logical_type(col.logical_type) {
                    return Err(denied());
                }
                (
                    Some((
                        format!("{} = ?", B::DIALECT.quote_identifier_path(col.name)),
                        vec![condition.value.to_sql_value_for_column::<T, B>(col)],
                    )),
                    Some(col.api_name),
                )
            }
            None => (None, None),
        };
        let row =
            super::authorize_subscription_row_matching::<T, B>(db, ctx, keys, None, target_link)
                .await?
                .ok_or_else(denied)?;
        authorize_subscription_keys::<T, B>(db, ctx, &row).await?;
        if let Some(field) = target_condition_field {
            super::check_field::<T, B>(db, ctx, Some(&row), field).await?;
        }
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn check_relation_source<'a, 'ctx, S, T, B>(
    db: &'a Database<B>,
    ctx: &'a Context<'ctx>,
    keys: &'a [SqlValue],
    target_keys: &'a [SqlValue],
    relation: &'static str,
    fields: &'a [(&'static str, &'static str)],
    source_condition: Option<PropagationCondition>,
    target_condition: Option<PropagationCondition>,
) -> BoxFuture<'a, Result<()>>
where
    B: OrmBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let denied = || OrmPublicError::forbidden().into_graphql_error();
        if fields.is_empty()
            || fields.len() > S::columns().len()
            || target_keys.len() != T::PRIMARY_KEYS.len()
            || target_keys.is_empty()
        {
            return Err(denied());
        }
        let mut predicates = T::PRIMARY_KEYS
            .iter()
            .map(|column| {
                format!(
                    "__gom_propagation_target.{} = ?",
                    B::DIALECT.render_identifier_path(column)
                )
            })
            .collect::<Vec<_>>();
        let mut bind_values = target_keys.to_vec();
        let mut source_fields = Vec::new();
        let mut target_fields = Vec::new();
        for (source, target) in fields {
            let source = find_source_column::<S>(source).ok_or_else(denied)?;
            let target = find_target_join_column::<T, B>(target).ok_or_else(denied)?;
            predicates.push(format!(
                "__gom_propagation_target.{} = {}.{}",
                B::DIALECT.quote_identifier_path(target.name),
                B::DIALECT.render_table_identifier_path(S::TABLE_NAME),
                B::DIALECT.quote_identifier_path(source.name)
            ));
            source_fields.push(source.api_name);
            target_fields.push(target.api_name);
        }
        let target_condition_col = if let Some(condition) = target_condition {
            let col = find_target_condition_column::<T, B>(condition.member).ok_or_else(denied)?;
            if !condition.value.matches_logical_type(col.logical_type) {
                return Err(denied());
            }
            predicates.push(format!(
                "__gom_propagation_target.{} = ?",
                B::DIALECT.quote_identifier_path(col.name)
            ));
            bind_values.push(condition.value.to_sql_value_for_column::<T, B>(col));
            target_fields.push(col.api_name);
            Some((col, condition))
        } else {
            None
        };
        let mut outer_predicates = vec![format!(
            "EXISTS (SELECT 1 FROM {} AS __gom_propagation_target WHERE {})",
            B::DIALECT.render_table_identifier_path(T::TABLE_NAME),
            predicates.join(" AND ")
        )];
        if let Some(condition) = source_condition {
            let col = find_source_column::<S>(condition.member).ok_or_else(denied)?;
            if !condition.value.matches_logical_type(col.logical_type) {
                return Err(denied());
            }
            outer_predicates.push(format!(
                "{}.{} = ?",
                B::DIALECT.render_table_identifier_path(S::TABLE_NAME),
                B::DIALECT.quote_identifier_path(col.name)
            ));
            bind_values.push(condition.value.to_sql_value_for_column::<S, B>(col));
            source_fields.push(col.api_name);
        }
        let clause = outer_predicates.join(" AND ");
        let row = super::authorize_subscription_row_matching::<S, B>(
            db,
            ctx,
            keys,
            None,
            Some((clause, bind_values)),
        )
        .await?
        .ok_or_else(denied)?;
        authorize_subscription_keys::<S, B>(db, ctx, &row).await?;
        for field in source_fields {
            super::check_field::<S, B>(db, ctx, Some(&row), field).await?;
        }
        super::check_field::<S, B>(db, ctx, Some(&row), relation).await?;
        let target_link = target_condition_col.map(|(col, condition)| {
            (
                format!("{} = ?", B::DIALECT.quote_identifier_path(col.name)),
                vec![condition.value.to_sql_value_for_column::<T, B>(col)],
            )
        });
        let target = super::authorize_subscription_row_matching::<T, B>(
            db,
            ctx,
            target_keys,
            None,
            target_link,
        )
        .await?
        .ok_or_else(denied)?;
        authorize_subscription_keys::<T, B>(db, ctx, &target).await?;
        for field in target_fields {
            super::check_field::<T, B>(db, ctx, Some(&target), field).await?;
        }
        Ok(())
    })
}

/// Release check for the first hop of a former target's invalidation.
///
/// The former edge no longer exists, so the current-edge predicate cannot
/// prove it. Instead require the transaction's commit receipt; that the hop
/// names exactly the transition's source, relation and former target; the
/// current source row and former target, each readable under entity,
/// visibility and row policies, with key, mapped-field, condition-field and
/// relation-field policies; that the former target still holds the former
/// tuple and any declared `target_condition`; and the host's explicit,
/// default-deny historical-edge decision.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_relation_transition<'a, 'ctx, S, T, B>(
    db: &'a Database<B>,
    ctx: &'a Context<'ctx>,
    transition: &'a crate::graphql::orm::RelationTransition,
    target_keys: &'a [SqlValue],
    fields: &'a [(&'static str, &'static str)],
    source_condition: Option<PropagationCondition>,
    target_condition: Option<PropagationCondition>,
) -> BoxFuture<'a, Result<()>>
where
    B: OrmBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let denied = || OrmPublicError::forbidden().into_graphql_error();
        if !transition.is_committed()
            || transition.source_entity() != S::entity_name()
            || transition.target_entity() != T::entity_name()
            || fields.is_empty()
            || fields.len() > S::columns().len()
            || fields.len() != transition.former_tuple().len()
            || target_keys.is_empty()
            || target_keys.len() != T::PRIMARY_KEYS.len()
            || target_keys != transition.former_target_keys()
        {
            return Err(denied());
        }
        let mut source_fields = Vec::new();
        let mut target_fields = Vec::new();
        let mut former_link = Vec::new();
        let mut former_values = transition.former_tuple().to_vec();
        for (source, target) in fields {
            let source = find_source_column::<S>(source).ok_or_else(denied)?;
            let target = find_target_join_column::<T, B>(target).ok_or_else(denied)?;
            former_link.push(format!(
                "{} = ?",
                B::DIALECT.quote_identifier_path(target.name)
            ));
            source_fields.push(source.api_name);
            target_fields.push(target.api_name);
        }
        if let Some(condition) = source_condition {
            let col = find_source_column::<S>(condition.member).ok_or_else(denied)?;
            if !condition.value.matches_logical_type(col.logical_type) {
                return Err(denied());
            }
            source_fields.push(col.api_name);
        }
        if let Some(condition) = target_condition {
            let col = find_target_condition_column::<T, B>(condition.member).ok_or_else(denied)?;
            if !condition.value.matches_logical_type(col.logical_type) {
                return Err(denied());
            }
            former_link.push(format!(
                "{} = ?",
                B::DIALECT.quote_identifier_path(col.name)
            ));
            former_values.push(condition.value.to_sql_value_for_column::<T, B>(col));
            target_fields.push(col.api_name);
        }
        let source = authorize_subscription_row::<S, B>(db, ctx, transition.source_keys(), None)
            .await?
            .ok_or_else(denied)?;
        authorize_subscription_keys::<S, B>(db, ctx, &source).await?;
        for field in source_fields {
            super::check_field::<S, B>(db, ctx, Some(&source), field).await?;
        }
        super::check_field::<S, B>(db, ctx, Some(&source), transition.relation()).await?;
        let target = super::authorize_subscription_row_matching::<T, B>(
            db,
            ctx,
            target_keys,
            None,
            Some((former_link.join(" AND "), former_values)),
        )
        .await?
        .ok_or_else(denied)?;
        authorize_subscription_keys::<T, B>(db, ctx, &target).await?;
        for field in target_fields {
            super::check_field::<T, B>(db, ctx, Some(&target), field).await?;
        }
        if !db
            .can_read_relation_transition(Some(ctx), transition, &source, &target)
            .await
            .map_err(graphql_error_from_callback)?
        {
            return Err(denied());
        }
        Ok(())
    })
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
mod hidden;
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub use hidden::HiddenSource;

/// Static descriptor for one upward `Changed` propagation relation edge.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct PropagationEdge {
    pub relation: &'static str,
    pub parent_action: ChangeAction,
    pub fields: &'static [(&'static str, &'static str)],
    pub source_condition: Option<PropagationCondition>,
    pub target_condition: Option<PropagationCondition>,
    pub source_authority: for<'ctx> fn(&Context<'ctx>) -> Result<()>,
    pub target_authority: for<'ctx> fn(&Context<'ctx>) -> Result<()>,
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
type QueueTargetFn<T, K, B> = for<'b, 'tx> fn(
    &'b mut crate::graphql::orm::MutationContext<'tx, B>,
    ChangeAction,
    ChangeAction,
    K,
    Option<&'b T>,
    &'b str,
    &'b str,
    Vec<String>,
    Vec<super::SubscriptionEventSource<B>>,
    bool,
);

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
type PropagateTargetFn<T, B> = for<'b, 'tx> fn(
    &'b mut crate::graphql::orm::MutationContext<'tx, B>,
    ChangeAction,
    &'b T,
    Option<&'b T>,
    &'b str,
    &'b str,
    Vec<String>,
    &'b mut std::collections::HashSet<String>,
    &'b [super::SubscriptionEventSource<B>],
    bool,
    Option<&'b Context<'b>>,
) -> BoxFuture<'b, crate::Result<()>>;

/// Entity-level function pointers for one hoisted upward propagation hop.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
pub struct PropagationHooks<S, T, K, B: crate::graphql::orm::WriteBackend> {
    pub source_keys: fn(&S) -> Vec<SqlValue>,
    pub target_keys: fn(&T) -> Vec<SqlValue>,
    pub target_key: fn(&T) -> K,
    /// Keep every hop of a companion write snapshot-free and commit-only.
    pub companion_origin: bool,
    pub queue_target: QueueTargetFn<T, K, B>,
    pub propagate_target: PropagateTargetFn<T, B>,
}

/// Read bounded propagation targets on the same pinned mutation transaction,
/// optionally requiring a declared `target_condition` equality predicate.
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
pub(super) async fn propagation_targets_matching<T, B>(
    context: &mut crate::graphql::orm::MutationContext<'_, B>,
    fields: &[&str],
    values: &[SqlValue],
    target_condition: Option<PropagationCondition>,
    remaining: usize,
) -> crate::Result<Vec<T>>
where
    B: crate::graphql::orm::WriteBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    propagation_targets_for_edge::<T, B>(
        false,
        context,
        fields,
        values,
        target_condition,
        remaining,
    )
    .await
}

#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
async fn propagation_targets_for_edge<T, B>(
    hidden: bool,
    context: &mut crate::graphql::orm::MutationContext<'_, B>,
    fields: &[&str],
    values: &[SqlValue],
    target_condition: Option<PropagationCondition>,
    remaining: usize,
) -> crate::Result<Vec<T>>
where
    B: crate::graphql::orm::WriteBackend,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    if fields.is_empty()
        || fields.len() != values.len()
        || remaining == 0
        || remaining > super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS
    {
        return Err(sqlx::Error::Protocol(
            "invalid generated propagation tuple/budget".into(),
        ));
    }
    let mut query = crate::graphql::orm::EntityQuery::<T, B>::new();
    for (field, value) in fields.iter().zip(values) {
        let column = if hidden {
            find_target_condition_column::<T, B>(field)
        } else {
            find_target_join_column::<T, B>(field)
        }
        .ok_or_else(|| {
            sqlx::Error::Protocol("unknown generated propagation target column".into())
        })?;
        query = query.where_clause(
            &format!("{} = ?", B::DIALECT.quote_identifier_path(column.name)),
            value.clone(),
        );
    }
    if let Some(condition) = target_condition {
        let column = find_target_condition_column::<T, B>(condition.member).ok_or_else(|| {
            sqlx::Error::Protocol("unknown generated propagation target condition column".into())
        })?;
        if !condition.value.matches_logical_type(column.logical_type) {
            return Ok(Vec::new());
        }
        query = query.where_clause(
            &format!("{} = ?", B::DIALECT.quote_identifier_path(column.name)),
            condition.value.to_sql_value_for_column::<T, B>(column),
        );
    }
    // A hidden hop needs only a uniqueness check. A second match suppresses
    // this hop without consuming an event or failing the originating write.
    // Ordinary edges still need one lookahead beyond the remaining budget.
    let limit = if hidden { 2 } else { remaining + 1 };
    let rows = query
        .paginate(&crate::graphql::orm::PageInput {
            limit: Some(limit as i64),
            offset: Some(0),
        })
        .fetch_all_in_transaction(context)
        .await?;
    if !hidden && rows.len() > remaining {
        return Err(sqlx::Error::Protocol(
            "generated propagation target budget exceeded".into(),
        ));
    }
    Ok(rows)
}

/// Evaluate one upward propagation relation hop inside the pinned mutation transaction.
///
/// Hoisted out of macro expansions to keep per-entity generated code minimal (#677).
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn propagate_relation_hop<'a, S, T, K, B>(
    hook_ctx: &'a mut crate::graphql::orm::MutationContext<'_, B>,
    action: ChangeAction,
    entity: &'a S,
    source_entity: &'a str,
    source_id: &'a str,
    path: &'a [String],
    visited: &'a mut std::collections::HashSet<String>,
    provenance: &'a [super::SubscriptionEventSource<B>],
    edge: &PropagationEdge,
    source_condition_value: Option<SqlValue>,
    bind_values: Option<Vec<SqlValue>>,
    hidden: Option<HiddenSource<S>>,
    hooks: PropagationHooks<S, T, K, B>,
    request: Option<&Context<'_>>,
) -> crate::Result<()>
where
    B: crate::graphql::orm::WriteBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    if let Some(condition) = edge.source_condition
        && !source_condition_value
            .as_ref()
            .is_some_and(|actual| condition.value.matches_sql_value(actual))
    {
        return Ok(());
    }
    let Some(bind_values) = bind_values else {
        return Ok(());
    };
    if provenance.len() >= super::MAX_SUBSCRIPTION_PROVENANCE_HOPS
        || visited.len() >= super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS
    {
        return Ok(());
    }
    // Companion projections have no writer request to forward. Do not
    // silently downgrade an ancestor's hidden proof to repository access.
    if hidden.is_some() && hooks.companion_origin {
        return Ok(());
    }
    let target_fields: Vec<&str> = edge.fields.iter().map(|(_, target)| *target).collect();
    let parent_entities = propagation_targets_for_edge::<T, B>(
        hidden.is_some(),
        hook_ctx,
        &target_fields,
        &bind_values,
        edge.target_condition,
        super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS - visited.len(),
    )
    .await?;
    if parent_entities.is_empty() || (hidden.is_some() && parent_entities.len() != 1) {
        return Ok(());
    }
    let source_keys = (hooks.source_keys)(entity);
    let source_id_key = crate::graphql::orm::composite_key_id(&source_keys);
    for mut parent_entity in parent_entities {
        if visited.len() >= super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS {
            break;
        }
        let parent_keys = (hooks.target_keys)(&parent_entity);
        let parent_id_string = crate::graphql::orm::composite_key_id(&parent_keys);
        // Reject cycles within this path, without discarding a
        // different path with different authorization witnesses.
        if provenance.iter().any(|source| {
            let (entity, id, _) = source.propagation_identity();
            entity == T::entity_name() && id == parent_id_string
        }) || (S::entity_name() == T::entity_name() && source_id_key == parent_id_string)
        {
            continue;
        }
        let mut next_path = path.to_vec();
        next_path.push(edge.relation.to_string());
        let mut next_provenance = provenance.to_vec();
        if let Some(config) = &hidden {
            let deleted =
                (action == ChangeAction::Deleted && provenance.is_empty()).then_some(entity);
            let Some((source, admitted)) = hidden::witness(
                hook_ctx,
                request,
                edge,
                config,
                &hooks,
                &source_keys,
                &parent_keys,
                deleted,
            )
            .await?
            else {
                continue;
            };
            // The first lookup established cardinality and identity only.
            // Queue and recurse with the exact row admitted by the policy.
            parent_entity = admitted;
            next_provenance.push(source);
        } else if action == ChangeAction::Deleted && provenance.is_empty() {
            // The FK tuple came from the deleted preimage inside this transaction.
            // Retain only the surviving parent's identity, conditions, and authority.
            next_provenance.push(
                super::SubscriptionEventSource::<B>::new_delete_target_conditional::<S, T>(
                    parent_keys.clone(),
                    edge.relation,
                    edge.source_condition,
                    edge.target_condition,
                    edge.target_authority,
                ),
            );
        } else {
            next_provenance.push(
                super::SubscriptionEventSource::<B>::new_relation_conditional::<S, T>(
                    source_keys.clone(),
                    edge.relation,
                    edge.fields.to_vec(),
                    edge.source_condition,
                    edge.target_condition,
                    edge.source_authority,
                ),
            );
        }
        let dedupe_key = serde_json::to_string(&(
            T::entity_name(),
            parent_id_string,
            source_entity,
            source_id,
            next_provenance
                .iter()
                .map(|source| source.propagation_identity())
                .collect::<Vec<_>>(),
        ))
        .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
        if visited.insert(dedupe_key) {
            (hooks.queue_target)(
                hook_ctx,
                edge.parent_action,
                action,
                (hooks.target_key)(&parent_entity),
                Some(&parent_entity),
                source_entity,
                source_id,
                next_path.clone(),
                next_provenance.clone(),
                hooks.companion_origin,
            );
            (hooks.propagate_target)(
                hook_ctx,
                action,
                &parent_entity,
                None,
                source_entity,
                source_id,
                next_path,
                visited,
                &next_provenance,
                hooks.companion_origin,
                request,
            )
            .await?;
        }
    }
    Ok(())
}

/// Evaluate one committed relation transition hop inside the pinned mutation transaction.
///
/// Hoisted out of macro expansions to keep per-entity generated code minimal (#677).
#[cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub async fn propagate_relation_transition_hop<'a, S, T, K, B>(
    hook_ctx: &'a mut crate::graphql::orm::MutationContext<'_, B>,
    action: ChangeAction,
    source_keys: &'a [SqlValue],
    before_tuple: Option<Vec<SqlValue>>,
    after_tuple: Option<Vec<SqlValue>>,
    source_entity: &'a str,
    source_id: &'a str,
    visited: &'a mut std::collections::HashSet<String>,
    edge: &PropagationEdge,
    hooks: PropagationHooks<S, T, K, B>,
    request: Option<&Context<'_>>,
) -> crate::Result<()>
where
    B: crate::graphql::orm::WriteBackend,
    S: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
    T: Entity + FromSqlRow<B> + Clone + Send + Sync + 'static,
{
    let Some((former_tuple, new_tuple)) = hook_ctx.__begin_relation_transition(
        crate::__private::GeneratedCallToken::__generated_code_only(),
        S::entity_name(),
        source_keys,
        edge.relation,
        before_tuple,
        after_tuple,
    ) else {
        return Ok(());
    };
    let queued: crate::Result<()> = async {
        if visited.len() >= super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS {
            return Ok(());
        }
        let target_fields: Vec<&str> = edge.fields.iter().map(|(_, target)| *target).collect();
        let new_target_keys = match new_tuple.as_ref() {
            Some(values) => {
                let targets = propagation_targets_matching::<T, B>(
                    hook_ctx,
                    &target_fields,
                    values,
                    edge.target_condition,
                    super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS - visited.len(),
                )
                .await?;
                match targets.as_slice() {
                    [target] => Some((hooks.target_keys)(target)),
                    _ => None,
                }
            }
            None => None,
        };
        let former_targets = propagation_targets_matching::<T, B>(
            hook_ctx,
            &target_fields,
            &former_tuple,
            edge.target_condition,
            super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS - visited.len(),
        )
        .await?;
        let source_identity = vec![(
            S::entity_name(),
            crate::graphql::orm::composite_key_id(source_keys),
            edge.relation,
        )];
        for parent_entity in former_targets {
            if visited.len() >= super::MAX_SUBSCRIPTION_PROPAGATION_EVENTS {
                return Ok(());
            }
            let parent_keys = (hooks.target_keys)(&parent_entity);
            let parent_id_string = crate::graphql::orm::composite_key_id(&parent_keys);
            if S::entity_name() == T::entity_name() && source_identity[0].1 == parent_id_string {
                continue;
            }
            // The same identity the transition's provenance reports, checked
            // before anything is issued.
            let dedupe_key = serde_json::to_string(&(
                T::entity_name(),
                &parent_id_string,
                source_entity,
                source_id,
                &source_identity,
            ))
            .map_err(|error| sqlx::Error::Protocol(error.to_string()))?;
            if !visited.insert(dedupe_key) {
                continue;
            }
            let parent_id = (hooks.target_key)(&parent_entity);
            let transition = hook_ctx.__issue_relation_transition::<S, T>(
                crate::__private::GeneratedCallToken::__generated_code_only(),
                edge.relation,
                source_keys.to_vec(),
                former_tuple.clone(),
                new_tuple.clone(),
                parent_keys,
                new_target_keys.clone(),
            );
            let next_path = vec![edge.relation.to_string()];
            let next_provenance = vec![
                super::SubscriptionEventSource::<B>::new_relation_transition_conditional::<S, T>(
                    transition,
                    edge.fields.to_vec(),
                    edge.source_condition,
                    edge.target_condition,
                    edge.source_authority,
                ),
            ];
            (hooks.queue_target)(
                hook_ctx,
                edge.parent_action,
                action,
                parent_id,
                Some(&parent_entity),
                source_entity,
                source_id,
                next_path.clone(),
                next_provenance.clone(),
                hooks.companion_origin,
            );
            (hooks.propagate_target)(
                hook_ctx,
                action,
                &parent_entity,
                None,
                source_entity,
                source_id,
                next_path,
                visited,
                &next_provenance,
                hooks.companion_origin,
                request,
            )
            .await?;
        }
        Ok(())
    }
    .await;
    hook_ctx
        .__end_relation_transition(crate::__private::GeneratedCallToken::__generated_code_only());
    queued
}
