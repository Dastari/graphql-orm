//! Ephemeral repository-only runtime schema and low-level record accessors for session activity.

use graphql_orm::graphql::orm::*;
use uuid::Uuid;

use crate::AiError;
use crate::persistence::{
    AiMessageRecord, AiRunFailureDispositionRecord, AiRunRecord, AiSessionEventRecord,
    AiSessionRecord,
};

pub(super) const SESSIONS: &str = "graphql_orm_ai_sessions";
pub(super) const EVENTS: &str = "graphql_orm_ai_session_events";
pub(super) const MESSAGES: &str = "graphql_orm_ai_messages";
pub(super) const RUNS: &str = "graphql_orm_ai_runs";
pub(super) const DISPOSITIONS: &str = "graphql_orm_ai_run_failure_dispositions";
pub(super) const REQUESTS: &str = "session_activity_requests";
pub(super) const MAX_SESSIONS: usize = 200;
/// This crate's own `graphql_orm_` tables, admitted by exact name; the ORM
/// refuses that companion-package prefix in every other runtime schema.
pub(super) const OWN_TABLES: [&str; 5] = [SESSIONS, EVENTS, MESSAGES, RUNS, DISPOSITIONS];

pub(super) fn safe<T, E>(result: Result<T, E>) -> Result<T, AiError> {
    result.map_err(|_| AiError::PersistenceFailed)
}

pub(super) fn field(
    schema: &ValidatedRuntimeSchema,
    table: &str,
    name: &str,
) -> Result<RuntimeFieldHandle, AiError> {
    let collection = safe(schema.resolve_collection(&safe(CollectionId::new(table))?))?;
    safe(schema.resolve_field(&collection, &safe(FieldId::new(format!("{table}.{name}")))?))
}

pub(super) fn uuid(
    schema: &ValidatedRuntimeSchema,
    row: &RuntimeRecord,
    table: &str,
    name: &str,
) -> Result<Uuid, AiError> {
    safe(row.uuid(&field(schema, table, name)?))
}

pub(super) fn text<'a>(
    schema: &ValidatedRuntimeSchema,
    row: &'a RuntimeRecord,
    table: &str,
    name: &str,
) -> Result<&'a str, AiError> {
    safe(row.string(&field(schema, table, name)?))
}

pub(super) fn limits() -> RuntimeQueryLimits {
    RuntimeQueryLimits {
        max_page_size: MAX_SESSIONS as u32,
        max_values_per_list: MAX_SESSIONS,
        ..Default::default()
    }
}

/// Ephemeral query description derived from owning entities, never a schema
/// synchronization/migration or a second persistent projection.
pub(super) fn query_schema() -> Result<ValidatedRuntimeSchema, AiError> {
    let mut schema = safe(RuntimeSchema::from_static_entities_for_repository(&[
        AiSessionRecord::metadata(),
        AiSessionEventRecord::metadata(),
        AiMessageRecord::metadata(),
        AiRunRecord::metadata(),
        AiRunFailureDispositionRecord::metadata(),
    ]))?;
    // Repository-only schemas cannot be compiled into runtime GraphQL.
    // These private primary keys already define the durable keyset identity.
    // The fixed server-authored query admits them only as deterministic tie
    // breakers; this does not expose a new client-selectable sort surface.
    for collection in &mut schema.collections {
        for field in &mut collection.fields {
            if collection.primary_key.contains(&field.id) {
                field.sortable = true;
            }
        }
    }
    let collection = schema
        .collections
        .iter_mut()
        .find(|item| item.physical_table == SESSIONS)
        .ok_or(AiError::PersistenceFailed)?;
    collection.relations.push(RuntimeRelation {
        description: None,
        classification: None,
        export: None,
        id: safe(RelationId::new(REQUESTS))?,
        api_name: REQUESTS.to_owned(),
        target: safe(CollectionId::new(EVENTS))?,
        key_pairs: vec![RelationKeyPair {
            source: safe(FieldId::new(format!("{SESSIONS}.id")))?,
            target: safe(FieldId::new(format!("{EVENTS}.session_id")))?,
        }],
        cardinality: RelationCardinality::Many,
        enforce_foreign_key: false,
        on_delete: None,
        join: None,
    });
    safe(schema.validate_with_reserved_tables(&OWN_TABLES))
}
