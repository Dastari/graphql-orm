//! Broker wire argument decoders, bounded dotted path validation, and stable error contracts.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::{AiCapabilityKind, AiError};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerDiscoverArguments {
    pub(super) text: String,
    #[serde(default)]
    pub(super) namespace: Option<String>,
    #[serde(default)]
    pub(super) kind: Option<AiCapabilityKind>,
    #[serde(default)]
    pub(super) entity_or_class: Option<String>,
    pub(super) maximum_results: u16,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerDescribeArguments {
    pub(super) capability_id: String,
    pub(super) candidate_fingerprint: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerDescribeTypeArguments {
    pub(super) loaded_reference: String,
    #[serde(default)]
    pub(super) operation: Option<String>,
    #[serde(rename = "type")]
    pub(super) type_name: String,
    #[serde(default)]
    pub(super) offset: Option<u32>,
    #[serde(default)]
    pub(super) limit: Option<u16>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerExecuteArgument {
    /// Dot-separated GraphQL input path. Decimal path components address
    /// bounded list positions, for example `filter.and.0.status.eq`.
    pub(super) name: String,
    pub(super) value: serde_json::Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerRelationshipArguments {
    pub(super) path: String,
    #[serde(default)]
    pub(super) arguments: Vec<BrokerExecuteArgument>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerRelationshipMaximumItems {
    pub(super) path: String,
    pub(super) maximum_items: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BrokerExecuteArguments {
    pub(super) loaded_reference: String,
    #[serde(default)]
    pub(super) operation: Option<String>,
    #[serde(default)]
    pub(super) arguments: Vec<BrokerExecuteArgument>,
    pub(super) selections: Vec<String>,
    #[serde(default)]
    pub(super) relationship_arguments: Vec<BrokerRelationshipArguments>,
    #[serde(default)]
    pub(super) relationship_maximum_items: Vec<BrokerRelationshipMaximumItems>,
    #[serde(default)]
    pub(super) maximum_items: Option<u32>,
}

pub(super) fn valid_graphql_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

pub(super) fn valid_broker_selection_path(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && !value.chars().any(char::is_control)
        && value.split('.').count() <= 12
        && value.split('.').all(valid_graphql_name)
}

pub(super) fn insert_broker_argument(
    root: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
    seen: &mut BTreeSet<String>,
) -> Result<(), AiError> {
    if path.is_empty() || path.len() > 256 || !seen.insert(path.to_owned()) {
        return Err(malformed_broker_arguments());
    }
    if !matches!(
        value,
        serde_json::Value::Null
            | serde_json::Value::Bool(_)
            | serde_json::Value::Number(_)
            | serde_json::Value::String(_)
    ) {
        return Err(malformed_broker_arguments());
    }
    let segments = path.split('.').collect::<Vec<_>>();
    if segments.is_empty()
        || segments.len() > 12
        || !valid_graphql_name(segments[0])
        || segments.iter().any(|segment| {
            segment.is_empty()
                || (!valid_graphql_name(segment)
                    && segment.parse::<usize>().map_or(true, |index| index >= 64))
        })
    {
        return Err(malformed_broker_arguments());
    }
    insert_broker_argument_segments(root, &segments, value)
}

fn insert_broker_argument_segments(
    current: &mut serde_json::Value,
    segments: &[&str],
    value: serde_json::Value,
) -> Result<(), AiError> {
    let Some((segment, remaining)) = segments.split_first() else {
        return Err(malformed_broker_arguments());
    };
    let final_segment = remaining.is_empty();
    match current {
        serde_json::Value::Object(object) => {
            if !valid_graphql_name(segment) {
                return Err(malformed_broker_arguments());
            }
            if final_segment {
                if object.insert((*segment).to_owned(), value).is_some() {
                    return Err(malformed_broker_arguments());
                }
                return Ok(());
            }
            let next_is_index = remaining[0].parse::<usize>().is_ok();
            let child = object.entry((*segment).to_owned()).or_insert_with(|| {
                if next_is_index {
                    serde_json::Value::Array(Vec::new())
                } else {
                    serde_json::Value::Object(serde_json::Map::new())
                }
            });
            insert_broker_argument_segments(child, remaining, value)
        }
        serde_json::Value::Array(array) => {
            let index = segment
                .parse::<usize>()
                .ok()
                .filter(|index| *index < 64)
                .ok_or_else(malformed_broker_arguments)?;
            if array.len() <= index {
                array.resize(index + 1, serde_json::Value::Null);
            }
            if final_segment {
                if !array[index].is_null() {
                    return Err(malformed_broker_arguments());
                }
                array[index] = value;
                return Ok(());
            }
            if array[index].is_null() {
                array[index] = if remaining[0].parse::<usize>().is_ok() {
                    serde_json::Value::Array(Vec::new())
                } else {
                    serde_json::Value::Object(serde_json::Map::new())
                };
            }
            insert_broker_argument_segments(&mut array[index], remaining, value)
        }
        _ => Err(malformed_broker_arguments()),
    }
}

/// Safe [`AiError::InvalidInput`] message for a broker selection this run does
/// not hold: an identifier discovery never returned to it, an unknown or
/// expired `loadedReference`, or lost process-local broker state.
///
/// The model-facing code is `selection_stale`
/// ([`crate::AiApplicationToolFailureCode::SelectionStale`]). It says nothing
/// about whether the named capability exists, so it cannot be used to probe
/// for capabilities the current principal cannot see.
pub const AI_CAPABILITY_SELECTION_STALE: &str = "broker capability selection is stale";

/// Safe [`AiError::InvalidInput`] message for a selection the run does hold
/// whose index, schema, catalogue, entry, capability or policy fingerprint no
/// longer matches the current published state.
///
/// The model-facing code is `capability_stale`
/// ([`crate::AiApplicationToolFailureCode::CapabilityStale`]): the earlier
/// candidate, planning contract and `loadedReference` are void, and the model
/// must discover and describe again. It is reported only for a candidate the
/// current principal was already shown or a capability it already loaded, so
/// it reveals no capability the principal could not see.
pub const AI_CAPABILITY_STALE: &str = "broker capability is stale";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` or `execute`
/// call whose `operation` is not one the loaded capability's description
/// returned, or that omits it where the capability has several.
///
/// The model-facing code is `invalid_arguments` with a fixed correction. It
/// is reported only for a capability the run holds, after its loaded
/// reference was matched, and names no operation.
pub const AI_CAPABILITY_OPERATION_INVALID: &str =
    "broker capability operation is not one the description returned";

/// Safe [`AiError::InvalidInput`] message for a `describe_type` call naming a
/// type the loaded operation's signature does not define.
///
/// The model-facing code is `invalid_arguments` with a fixed correction.
pub const AI_CAPABILITY_TYPE_UNKNOWN: &str =
    "broker capability type is not defined by the signature";

pub(super) fn stale_selection() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_SELECTION_STALE.to_owned())
}

pub(super) fn stale_capability() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_STALE.to_owned())
}

pub(super) fn invalid_operation() -> AiError {
    AiError::InvalidInput(AI_CAPABILITY_OPERATION_INVALID.to_owned())
}

pub(super) fn malformed_broker_arguments() -> AiError {
    AiError::InvalidInput("broker arguments are invalid".to_owned())
}
