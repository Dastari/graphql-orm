//! Bounded primary-key metadata reader for session activity lookups.

use std::collections::{BTreeMap, BTreeSet};

use graphql_orm::db::Database;
use graphql_orm::graphql::orm::*;
use uuid::Uuid;

use super::schema::{MAX_SESSIONS, field, limits, safe};
use crate::{AiError, AiOrmBackend};

pub(super) async fn read_metadata(
    database: &Database<AiOrmBackend>,
    schema: &ValidatedRuntimeSchema,
    table: &str,
    key: &str,
    ids: Vec<Uuid>,
    columns: &[&str],
) -> Result<BTreeMap<Uuid, RuntimeRecord>, AiError> {
    let ids = ids.into_iter().collect::<BTreeSet<_>>();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    if ids.len() > MAX_SESSIONS {
        return Err(AiError::PersistenceFailed);
    }
    let collection = safe(schema.resolve_collection(&safe(CollectionId::new(table))?))?;
    let fields = columns
        .iter()
        .map(|column| field(schema, table, column))
        .collect::<Result<Vec<_>, _>>()?;
    let key_field = field(schema, table, key)?;
    let predicate = safe(schema.runtime_list(
        &collection,
        &key_field,
        RuntimeListOperator::In,
        ids.iter().copied().map(RuntimeValue::Uuid).collect(),
        limits(),
    ))?;
    let request = safe(schema.runtime_read_request(
        &collection,
        &safe(schema.resolve_projection(&collection, &fields))?,
        Some(predicate),
        safe(schema.runtime_order(&collection, None, limits()))?,
        RuntimePageRequest::first(ids.len() as i64, None),
        false,
        limits(),
    ))?;
    let result = safe(database.execute_runtime_read(&request, None).await)?;
    if result.page_info.has_next_page {
        return Err(AiError::PersistenceFailed);
    }
    result
        .edges
        .into_iter()
        .map(|edge| Ok((safe(edge.node.uuid(&key_field))?, edge.node)))
        .collect()
}
