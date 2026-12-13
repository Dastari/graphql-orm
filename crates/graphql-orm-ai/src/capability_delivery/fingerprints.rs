//! Principal, JSON and principal-visible fingerprints.

use std::collections::BTreeSet;

use agql_auth::PrincipalReference;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{AiCapabilityIndexEntry, AiCapabilityKind, AiToolId};

pub(super) fn valid_binding_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}

pub(super) fn principal_reference_fingerprint(reference: &PrincipalReference) -> String {
    let encoded = serde_json::to_vec(reference)
        .expect("PrincipalReference contains only serializable safe reference values");
    hex::encode(Sha256::digest(encoded))
}

pub(super) fn hash_json(value: &serde_json::Value) -> String {
    let encoded = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(Sha256::digest(encoded))
}

/// Fingerprint of what one principal is shown of `entry`: its model-facing
/// metadata and contract fingerprint and, for an entity, exactly the
/// `admitted` roots with theirs.
///
/// It covers nothing host policy hides and no catalogue-wide fingerprint, so
/// an edit to a root the principal is denied, to another capability or to
/// another target leaves it unchanged. It decides only whether a held
/// selection is reported as [`AI_CAPABILITY_STALE`](super::AI_CAPABILITY_STALE); execution always binds
/// the exact current capability.
pub(super) fn visible_fingerprint(
    entry: &AiCapabilityIndexEntry,
    admitted: &BTreeSet<AiToolId>,
) -> String {
    let entity = entry.kind == AiCapabilityKind::GeneratedEntity;
    let operations = entry
        .operations
        .iter()
        .filter(|member| admitted.contains(&member.capability_id))
        .map(|member| {
            json!({
                "id": member.capability_id.as_str(),
                "operation": member.operation_name,
                "shape": member.operation_shape,
                "description": member.description,
                "resultDescription": member.result_description,
                "resultRecordCost": member.result_record_cost,
                "risk": member.risk,
                "approval": member.approval,
                "contract": member.contract_fingerprint,
            })
        })
        .collect::<Vec<_>>();
    hash_json(&json!({
        "version": 1,
        "id": entry.id.as_str(),
        "kind": entry.kind,
        "name": entry.name,
        "description": entry.description,
        "namespace": entry.namespace,
        "entity": entry.entity_name,
        "operation": entry.operation_name,
        "shape": entry.operation_shape,
        "scalarFields": entry.scalar_fields,
        "relationships": entry.relationships,
        "aggregates": entry.aggregate_features,
        "resultClassification": entry.result_classification,
        // An entity's own risk, result summaries and contract combine all
        // of its roots, hidden ones included; its admitted roots stand in.
        "resultDescription": (!entity).then_some(&entry.result_description),
        "resultRecordCost": (!entity).then_some(entry.result_record_cost),
        "risk": (!entity).then_some(entry.risk),
        "approval": (!entity).then_some(entry.approval),
        "contract": (!entity).then_some(&entry.contract_fingerprint),
        "operations": operations,
    }))
}
