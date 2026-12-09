//! Bounded five-query session activity page reader.

use std::collections::BTreeMap;

use graphql_orm::db::Database;
use graphql_orm::graphql::orm::*;

use super::activity_state;
use super::metadata::read_metadata;
use super::schema::{
    DISPOSITIONS, EVENTS, MAX_SESSIONS, MESSAGES, REQUESTS, RUNS, SESSIONS, field, limits,
    query_schema, safe, text, uuid,
};
use crate::{AiError, AiOrmBackend, AiSessionActivity, AiSessionActivityState, AiSessionEdge};

/// At most five metadata queries for the entire page: owned anchors, one latest
/// run-request shell per session, retry dispositions if needed, runs, and inputs.
/// The ORM batches one LIMIT 2 (one result plus sentinel) branch per parent into
/// one statement. It never hydrates full history or protected payloads.
pub(crate) async fn session_activity(
    database: &Database<AiOrmBackend>,
    principal_kind: &str,
    principal_subject: &str,
    edges: &[AiSessionEdge],
) -> Result<Vec<AiSessionActivity>, AiError> {
    if edges.len() > MAX_SESSIONS {
        return Err(AiError::InvalidInput(
            "session activity page exceeds 200 rows".to_owned(),
        ));
    }
    if edges.is_empty() {
        return Ok(Vec::new());
    }
    if AiOrmBackend::DIALECT == DatabaseBackend::Mssql {
        return Err(AiError::InvalidConfiguration(
            "SQL Server does not support the runtime relation batches required by the session activity list"
                .to_owned(),
        ));
    }
    let schema = query_schema()?;
    let sessions = safe(schema.resolve_collection(&safe(CollectionId::new(SESSIONS))?))?;
    let events = safe(schema.resolve_collection(&safe(CollectionId::new(EVENTS))?))?;
    let requests = safe(schema.resolve_relation(&sessions, &safe(RelationId::new(REQUESTS))?))?;
    let session_id = field(&schema, SESSIONS, "id")?;
    let message_head = field(&schema, SESSIONS, "message_head")?;
    let owned = safe(schema.runtime_and(
        &sessions,
        vec![
            safe(schema.runtime_list(
                &sessions,
                &session_id,
                RuntimeListOperator::In,
                edges
                    .iter()
                    .map(|edge| RuntimeValue::Uuid(edge.node.id))
                    .collect(),
                limits(),
            ))?,
            safe(schema.runtime_compare(
                &sessions,
                &field(&schema, SESSIONS, "owner_principal_kind")?,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String(principal_kind.to_owned()),
                limits(),
            ))?,
            safe(schema.runtime_compare(
                &sessions,
                &field(&schema, SESSIONS, "owner_subject")?,
                RuntimeScalarOperator::Eq,
                RuntimeValue::String(principal_subject.to_owned()),
                limits(),
            ))?,
            safe(schema.runtime_list(
                &sessions,
                &field(&schema, SESSIONS, "state")?,
                RuntimeListOperator::In,
                vec![
                    RuntimeValue::String("active".to_owned()),
                    RuntimeValue::String("archived".to_owned()),
                ],
                limits(),
            ))?,
        ],
        limits(),
    ))?;
    let parents = safe(
        database
            .execute_runtime_anchored_read(
                &safe(schema.runtime_read_request_with_relation_keys(
                    &sessions,
                    &safe(schema.resolve_projection(
                        &sessions,
                        &[session_id.clone(), message_head.clone()],
                    ))?,
                    Some(owned),
                    safe(schema.runtime_order(&sessions, None, limits()))?,
                    RuntimePageRequest::first(edges.len() as i64, None),
                    false,
                    std::slice::from_ref(&requests),
                    limits(),
                ))?,
                None,
            )
            .await,
    )?;
    if parents.edges.len() != edges.len() {
        return Err(AiError::Conflict);
    }
    let anchors = safe(parents.relation_parents(&requests))?;
    let event_run = field(&schema, EVENTS, "run_id")?;
    let event_type = field(&schema, EVENTS, "event_type")?;
    let sequence = field(&schema, EVENTS, "sequence")?;
    let queued = safe(schema.runtime_list(
        &events,
        &event_type,
        RuntimeListOperator::In,
        vec![
            RuntimeValue::String("message_queued".to_owned()),
            RuntimeValue::String("run_retry_queued".to_owned()),
        ],
        limits(),
    ))?;
    let order = safe(schema.runtime_order(
        &events,
        Some(vec![RuntimeOrderInput {
            field: sequence,
            direction: RuntimeOrderDirection::Desc,
            nulls: RuntimeNullPlacement::Last,
        }]),
        limits(),
    ))?;
    let request_batch =
        safe(
            database
                .execute_runtime_relation_batch(
                    &safe(schema.runtime_relation_batch_request(
                        &requests,
                        anchors,
                        &safe(schema.resolve_projection(
                            &events,
                            &[event_run.clone(), event_type.clone()],
                        ))?,
                        Some(queued),
                        order,
                        RuntimeRelationSelection::ToMany {
                            pages: vec![RuntimePageRequest::first(1, None); parents.edges.len()],
                            include_count: false,
                        },
                        RuntimeRelationLimits {
                            max_parents: MAX_SESSIONS,
                            max_compatible_groups: MAX_SESSIONS,
                            max_bind_parameters: 999,
                            ..Default::default()
                        },
                    ))?,
                    None,
                )
                .await,
        )?;
    let mut chosen = BTreeMap::new();
    let mut retry_sources = Vec::new();
    let mut activities = BTreeMap::new();
    for (parent, result) in parents.edges.iter().zip(request_batch.results) {
        let id = safe(parent.node.uuid(&session_id))?;
        let RuntimeRelationValue::ToMany(events) = result.value else {
            return Err(AiError::PersistenceFailed);
        };
        let mut activity = AiSessionActivity {
            session_id: id,
            state: None,
            run_id: None,
            input_message_sequence: None,
            started_at: None,
        };
        if let Some(event) = events.edges.first() {
            let is_retry = safe(event.node.string(&event_type))? == "run_retry_queued";
            if let RuntimeFieldState::Value(RuntimeValue::Uuid(run_id)) =
                safe(event.node.state(&event_run))?
            {
                chosen.insert(id, (*run_id, is_retry));
                if is_retry {
                    retry_sources.push(*run_id);
                }
            }
        } else if safe(parent.node.integer(&message_head))? == 0 {
            activity.state = Some(AiSessionActivityState::Prompt);
        }
        activities.insert(id, activity);
    }
    let dispositions = read_metadata(
        database,
        &schema,
        DISPOSITIONS,
        "source_run_id",
        retry_sources,
        &[
            "source_run_id",
            "session_id",
            "principal_kind",
            "principal_subject",
            "input_message_id",
            "disposition",
            "retry_run_id",
        ],
    )
    .await?;
    let mut selected = BTreeMap::new();
    for (id, (source_run, is_retry)) in chosen {
        if is_retry {
            let Some(disposition) = dispositions.get(&source_run) else {
                continue;
            };
            if uuid(&schema, disposition, DISPOSITIONS, "session_id")? != id
                || text(&schema, disposition, DISPOSITIONS, "principal_kind")? != principal_kind
                || text(&schema, disposition, DISPOSITIONS, "principal_subject")?
                    != principal_subject
                || text(&schema, disposition, DISPOSITIONS, "disposition")? != "retried"
            {
                return Err(AiError::PersistenceFailed);
            }
            selected.insert(
                id,
                (
                    uuid(&schema, disposition, DISPOSITIONS, "retry_run_id")?,
                    Some(uuid(
                        &schema,
                        disposition,
                        DISPOSITIONS,
                        "input_message_id",
                    )?),
                ),
            );
        } else {
            selected.insert(id, (source_run, None));
        }
    }
    let runs = read_metadata(
        database,
        &schema,
        RUNS,
        "id",
        selected.values().map(|(id, _)| *id).collect(),
        &[
            "id",
            "session_id",
            "input_message_id",
            "state",
            "created_at",
        ],
    )
    .await?;
    let input_ids = runs
        .values()
        .map(|row| uuid(&schema, row, RUNS, "input_message_id"))
        .collect::<Result<Vec<_>, _>>()?;
    let messages = read_metadata(
        database,
        &schema,
        MESSAGES,
        "id",
        input_ids,
        &["id", "session_id", "message_role", "sequence"],
    )
    .await?;
    for (id, (run_id, retry_input)) in selected {
        let Some(run) = runs.get(&run_id) else {
            continue;
        };
        if uuid(&schema, run, RUNS, "session_id")? != id {
            return Err(AiError::PersistenceFailed);
        }
        let input_id = uuid(&schema, run, RUNS, "input_message_id")?;
        if retry_input.is_some_and(|expected| expected != input_id) {
            return Err(AiError::PersistenceFailed);
        }
        let Some(input) = messages.get(&input_id) else {
            continue;
        };
        if uuid(&schema, input, MESSAGES, "session_id")? != id
            || text(&schema, input, MESSAGES, "message_role")? != "user"
        {
            return Err(AiError::PersistenceFailed);
        }
        let activity = activities.get_mut(&id).ok_or(AiError::PersistenceFailed)?;
        activity.run_id = Some(run_id);
        activity.input_message_sequence =
            Some(safe(input.integer(&field(&schema, MESSAGES, "sequence")?))?);
        activity.started_at = Some(safe(run.integer(&field(&schema, RUNS, "created_at")?))?);
        activity.state = activity_state(text(&schema, run, RUNS, "state")?);
    }
    edges
        .iter()
        .map(|edge| {
            activities
                .remove(&edge.node.id)
                .ok_or(AiError::PersistenceFailed)
        })
        .collect()
}
