#![deny(missing_docs)]

use super::super::query::Entity;
use super::decimal::{DecimalDef, DecimalValue};
use super::metadata::EntityMetadata;
use super::mutation_types::{EntityState, MutationFieldValue};
use super::sql_value::SqlValue;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static QUERY_COUNT: AtomicUsize = AtomicUsize::new(0);

pub(super) const REDACTED_EVENT_VALUE: &str = "[redacted]";

pub(super) fn entity_has_sensitive_fields(
    policies: &[super::super::RepositoryFieldPolicyDef],
) -> bool {
    policies.iter().any(|policy| policy.sensitive)
}

pub(super) fn entity_has_sensitive_primary_key(
    metadata: &EntityMetadata,
    policies: &[super::super::RepositoryFieldPolicyDef],
) -> bool {
    policies
        .iter()
        .filter(|policy| policy.sensitive)
        .any(|policy| {
            metadata
                .fields
                .iter()
                .any(|column| column.rust_name == policy.rust_name && column.is_primary_key)
        })
}

pub(super) fn is_sensitive_change_field(
    metadata: &EntityMetadata,
    policies: &[super::super::RepositoryFieldPolicyDef],
    field: &str,
) -> bool {
    policies
        .iter()
        .filter(|policy| policy.sensitive)
        .any(|policy| {
            policy.rust_name == field
                || policy.api_name == field
                || metadata
                    .fields
                    .iter()
                    .any(|column| column.rust_name == policy.rust_name && column.name == field)
        })
}

pub(super) fn is_sort_key_shadow_change_field(metadata: &EntityMetadata, field: &str) -> bool {
    metadata.fields.iter().any(|column| {
        column.name == field && super::super::__is_sort_key_shadow_field(metadata, column)
    })
}

pub(super) fn has_sort_key_shadow_changes(
    metadata: &EntityMetadata,
    changes: &[MutationFieldValue],
) -> bool {
    changes
        .iter()
        .any(|change| is_sort_key_shadow_change_field(metadata, &change.field))
}

pub(super) fn filter_sort_key_shadow_changes(
    metadata: &EntityMetadata,
    mut changes: Vec<MutationFieldValue>,
) -> Vec<MutationFieldValue> {
    if !has_sort_key_shadow_changes(metadata, &changes) {
        return changes;
    }
    changes.retain(|change| !is_sort_key_shadow_change_field(metadata, &change.field));
    changes
}

pub(super) fn redact_mutation_changes(
    metadata: &EntityMetadata,
    policies: &[super::super::RepositoryFieldPolicyDef],
    mut changes: Vec<MutationFieldValue>,
) -> Vec<MutationFieldValue> {
    if !entity_has_sensitive_fields(policies) {
        return changes;
    }
    for change in &mut changes {
        if is_sensitive_change_field(metadata, policies, &change.field) {
            change.value = SqlValue::String(REDACTED_EVENT_VALUE.to_string());
        }
    }
    changes
}

/// Pair field names with bound values as mutation-hook change entries.
///
/// `fields` and `values` are zipped, so the longer slice's extra elements are dropped.
/// Each value is cloned. On SQL Server a typed-parameter wrapper around a temporal value
/// is unwrapped, so a hook sees the logical value rather than the transport hint.
///
/// This helper does **not** strip internal sort-key shadow columns and does **not**
/// redact sensitive fields. Generated code calls the entity-aware variant instead; do
/// not hand the output of this function to hooks for an entity that declares sensitive
/// fields.
pub fn mutation_changes(fields: &[&str], values: &[SqlValue]) -> Vec<MutationFieldValue> {
    fields
        .iter()
        .zip(values.iter())
        .map(|(field, value)| {
            // Assignment hints affect transport only, not the logical value
            // reported to mutation hooks.
            #[cfg(feature = "_mssql")]
            let value = match value {
                SqlValue::MssqlTyped(typed)
                    if matches!(
                        typed.parameter_type(),
                        super::sql_value::MssqlParameterType::Temporal(_)
                            | super::sql_value::MssqlParameterType::TemporalText
                    ) =>
                {
                    typed.value()
                }
                value => value,
            };
            MutationFieldValue {
                field: (*field).to_string(),
                value: value.clone(),
            }
        })
        .collect()
}

/// Build mutation-hook change entries for `T`, stripping internal sort-key
/// shadow columns and redacting every sensitive field value (key or non-key)
/// with `"[redacted]"`.
#[doc(hidden)]
pub fn mutation_changes_for_entity<T: Entity>(
    fields: &[&str],
    values: &[SqlValue],
) -> Vec<MutationFieldValue> {
    let metadata = T::metadata();
    let changes = filter_sort_key_shadow_changes(metadata, mutation_changes(fields, values));
    redact_mutation_changes(metadata, T::repository_field_policies(), changes)
}

fn collect_entity_sensitive_fields<T: Entity>() -> Vec<&'static str> {
    let policies = T::repository_field_policies();
    let metadata = T::metadata();
    let mut sensitive_fields: Vec<&'static str> = Vec::new();
    for policy in policies.iter().filter(|policy| policy.sensitive) {
        sensitive_fields.push(policy.rust_name);
        sensitive_fields.push(policy.api_name);
        for column in metadata
            .fields
            .iter()
            .filter(|column| column.rust_name == policy.rust_name)
        {
            sensitive_fields.push(column.name);
        }
    }
    sensitive_fields.extend_from_slice(T::__gom_sensitive_json_keys());
    sensitive_fields
}

fn redact_json_object_fields(json: &mut serde_json::Value, sensitive_fields: &[&str]) {
    if let serde_json::Value::Object(fields) = json {
        for field in sensitive_fields {
            if fields.contains_key(*field) {
                fields.insert(
                    (*field).to_string(),
                    serde_json::Value::String(REDACTED_EVENT_VALUE.to_string()),
                );
            }
        }
    }
}

/// Capture mutation-hook entity state for `T`, preserving the typed row for
/// `event.before::<T>()` / `event.after::<T>()` while redacting sensitive
/// fields in the JSON view (`EntityState::as_json()`).
#[doc(hidden)]
pub fn entity_state_for_entity<T>(value: &T) -> crate::Result<EntityState>
where
    T: Entity + serde::Serialize + Clone + Send + Sync + 'static,
{
    let policies = T::repository_field_policies();
    if !entity_has_sensitive_fields(policies) {
        return entity_state(value);
    }
    let sensitive_fields = collect_entity_sensitive_fields::<T>();
    let mut json =
        serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    redact_json_object_fields(&mut json, &sensitive_fields);
    Ok(EntityState {
        value: Arc::new(value.clone()),
        json,
    })
}

/// Capture mutation-hook state for repository-only entities with sensitive
/// fields: redacts the JSON view and replaces the type-erased value with the
/// redacted JSON object, matching repository-only entity redaction on `main`.
#[doc(hidden)]
pub fn entity_state_redacted_for_entity<T>(value: &T) -> crate::Result<EntityState>
where
    T: Entity + serde::Serialize,
{
    let sensitive_fields = collect_entity_sensitive_fields::<T>();
    entity_state_redacted(value, &sensitive_fields)
}

/// An error type that bound-value helpers such as [`json_sql_value`] and
/// [`decimal_sql_value`] can fail with.
///
/// It lets the same helper serve both repository code, which fails with [`sqlx::Error`],
/// and GraphQL resolvers, which fail with [`async_graphql::Error`].
pub trait OrmResultError {
    /// Convert an [`sqlx::Error`] into this error type.
    ///
    /// The [`sqlx::Error`] implementation returns the error unchanged. The
    /// [`async_graphql::Error`] implementation maps it to a safe public error through
    /// [`graphql_error_from_sqlx`](crate::graphql::errors::graphql_error_from_sqlx),
    /// so driver details do not reach a client.
    fn from_sqlx_error(error: sqlx::Error) -> Self;
}

impl OrmResultError for sqlx::Error {
    fn from_sqlx_error(error: sqlx::Error) -> Self {
        error
    }
}

impl OrmResultError for async_graphql::Error {
    fn from_sqlx_error(error: sqlx::Error) -> Self {
        crate::graphql::errors::graphql_error_from_sqlx(error)
    }
}

/// Serialize `value` to a JSON bind value, [`SqlValue::Json`].
///
/// # Errors
///
/// Returns `E::from_sqlx_error` of an encode error when `value` cannot be serialized to
/// JSON, for example a map with non-string keys.
pub fn json_sql_value<T, E>(value: &T) -> Result<SqlValue, E>
where
    T: serde::Serialize,
    E: OrmResultError,
{
    let json = serde_json::to_value(value)
        .map_err(|error| E::from_sqlx_error(sqlx::Error::Encode(Box::new(error))))?;
    Ok(SqlValue::Json(json))
}

/// Converts a Decimal to an exact backend-neutral bind value.
pub fn decimal_sql_value<E>(
    value: rust_decimal::Decimal,
    definition: DecimalDef,
) -> Result<SqlValue, E>
where
    E: OrmResultError,
{
    DecimalValue::new(value, definition)
        .map(SqlValue::Decimal)
        .map_err(|error| E::from_sqlx_error(sqlx::Error::Encode(Box::new(error))))
}

/// Capture mutation-hook state for `value`: a clone of the typed row and its JSON form.
///
/// The state is **not redacted**: the JSON view holds every serialized field and a hook can
/// downcast the typed value. Generated code for an entity with sensitive fields uses
/// [`entity_state_for_entity`] or [`entity_state_redacted_for_entity`], which redact.
///
/// # Errors
///
/// Returns an encode error when `value` cannot be serialized to JSON.
pub fn entity_state<T>(value: &T) -> crate::Result<EntityState>
where
    T: serde::Serialize + Clone + Send + Sync + 'static,
{
    let json = serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    Ok(EntityState {
        value: Arc::new(value.clone()),
        json,
    })
}

/// Capture mutation-hook state while replacing selected top-level fields.
///
/// The retained type-erased value is the redacted JSON object rather than the
/// original entity, so a mutation hook cannot recover protected fields by
/// downcasting the state back to the entity type.
#[doc(hidden)]
pub fn entity_state_redacted<T>(value: &T, sensitive_fields: &[&str]) -> crate::Result<EntityState>
where
    T: serde::Serialize,
{
    let mut json =
        serde_json::to_value(value).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
    redact_json_object_fields(&mut json, sensitive_fields);
    Ok(EntityState {
        value: Arc::new(json.clone()),
        json,
    })
}

/// Reset the process-wide executed-statement counter to zero.
///
/// The counter is shared by every database and every thread in the process, so tests that
/// compare counts must not run concurrently with other ORM work. See [`query_count`].
pub fn reset_query_count() {
    QUERY_COUNT.store(0, Ordering::SeqCst);
}

/// The number of statements the ORM has executed since the last [`reset_query_count`].
///
/// Every statement run through the ORM's execution helpers adds one, in all builds. A
/// paired read counts two and an admitted read counts its prelude, admission query and
/// reads. The counter is process-wide, so use it to assert that a code path issued no
/// queries, or a bounded number, in single-threaded tests.
pub fn query_count() -> usize {
    QUERY_COUNT.load(Ordering::SeqCst)
}

pub(super) fn record_query() {
    QUERY_COUNT.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn record_executed_query() {
    record_query();
}
