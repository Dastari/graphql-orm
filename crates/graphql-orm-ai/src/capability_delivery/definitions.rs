//! Frozen broker tool definitions and provider aliases.

use graphql_orm_ai_tool_profiles::AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::constants::{
    AI_CAPABILITY_BROKER_VERSION, AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET,
    AI_CAPABILITY_BROWSE_PAGE_MAXIMUM, AI_CAPABILITY_BROWSE_TOOL_ID,
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
    AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID,
};
use super::fingerprints::hash_json;
use crate::{AiToolId, ModelToolDefinition};

/// `index_fingerprint` is `Some` only for client-deferred delivery, whose
/// installed definitions are catalogue-derived. The fixed broker passes `None`:
/// its three definitions depend on the broker protocol version alone, so a
/// catalogue change never alters the retained provider surface.
pub(super) fn discovery_definition(index_fingerprint: Option<&str>) -> ModelToolDefinition {
    broker_definition(
        AI_CAPABILITY_DISCOVER_TOOL_ID,
        "graphql_capabilities_discover",
        "Search the current reviewed GraphQL read-query capability index.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": 1024},
                "namespace": {"type": ["string", "null"], "maxLength": 256},
                "kind": {"type": ["string", "null"], "enum": ["generated_query", null]},
                "entityOrClass": {"type": ["string", "null"], "maxLength": 256},
                "maximumResults": {"type": "integer", "minimum": 1, "maximum": 32}
            },
            "required": ["text", "maximumResults"],
            "additionalProperties": false
        }),
    )
}

fn fixed_discovery_definition() -> ModelToolDefinition {
    broker_definition(
        AI_CAPABILITY_DISCOVER_TOOL_ID,
        "graphql_capabilities_discover",
        "Search the current reviewed capabilities. A generated_entity candidate covers every read operation of one entity; its operations list names them. A generated_mutation candidate is a change this run may request; describe reports whether it needs approval. A generated_subscription candidate waits for one matching event. Describe a candidate with its capabilityId and candidateReference.",
        None,
        json!({
            "type": "object",
            "properties": {
                "text": {"type": "string", "maxLength": 1024},
                "namespace": {"type": ["string", "null"], "maxLength": 256},
                "kind": {
                    "type": ["string", "null"],
                    "enum": ["generated_query", "generated_entity", "reviewed_static", "generated_mutation", "generated_subscription", null],
                    "description": "generated_query: every generated read; generated_entity: entity capabilities only; reviewed_static: reviewed tools only; generated_mutation: generated mutations only; generated_subscription: generated event waits only."
                },
                "entityOrClass": {"type": ["string", "null"], "maxLength": 256},
                "maximumResults": {"type": "integer", "minimum": 1, "maximum": 32}
            },
            "required": ["text", "maximumResults"],
            "additionalProperties": false
        }),
    )
}

/// Fingerprint of the frozen fixed-broker execute definition of the current
/// broker version: the only provider-facing identity a broker-routed
/// tool-call row may carry.
pub(crate) fn fixed_broker_execute_fingerprint() -> &'static str {
    static FINGERPRINT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        fixed_broker_definitions()
            .into_iter()
            .find(|definition| definition.tool_id == AI_CAPABILITY_EXECUTE_TOOL_ID)
            .map(|definition| definition.fingerprint)
            .unwrap_or_default()
    })
}

pub(super) fn fixed_broker_definitions() -> Vec<ModelToolDefinition> {
    let index_fingerprint = None;
    let discover = fixed_discovery_definition();
    let browse = broker_definition(
        AI_CAPABILITY_BROWSE_TOOL_ID,
        "graphql_capabilities_browse",
        "Browse the current reviewed capabilities by hierarchy when a search is ambiguous. level namespaces lists the logical namespaces; capabilities lists the capabilities of one namespace, optionally of one entity; operations lists the operations of one entity capability. Every listed capability can be described with its capabilityId and candidateReference. Page with offset and nextOffset.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "level": {"type": "string", "enum": ["namespaces", "capabilities", "operations"]},
                "namespace": {
                    "type": ["string", "null"], "maxLength": 256,
                    "description": "Namespace from level namespaces. Required for capabilities and operations."
                },
                "entity": {
                    "type": ["string", "null"], "maxLength": 256,
                    "description": "Entity name. Optional for capabilities; required for operations."
                },
                "offset": {"type": ["integer", "null"], "minimum": 0, "maximum": AI_CAPABILITY_BROWSE_MAXIMUM_OFFSET},
                "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": AI_CAPABILITY_BROWSE_PAGE_MAXIMUM}
            },
            "required": ["level"],
            "additionalProperties": false
        }),
    );
    let describe = broker_definition(
        AI_CAPABILITY_DESCRIBE_TOOL_ID,
        "graphql_capabilities_describe",
        "Load one exact current capability. Returns a loadedReference and one compact typed signature per operation; expand any named type with graphql_capabilities_describe_type.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "capabilityId": {"type": "string", "maxLength": 200},
                "candidateReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact candidateReference of a discover or browse candidate returned in this run."
                }
            },
            "required": ["capabilityId", "candidateReference"],
            "additionalProperties": false
        }),
    );
    let describe_type = broker_definition(
        AI_CAPABILITY_DESCRIBE_TYPE_TOOL_ID,
        "graphql_capabilities_describe_type",
        "Expand one named type of a loaded capability's signature: an input type from inputTypes, select, or select.<relationship path>. Long types are paged with offset.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "loadedReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact loadedReference returned by the matching describe call."
                },
                "operation": {
                    "type": ["string", "null"], "minLength": 1, "maxLength": 256,
                    "description": "Operation of an entity capability, from its describe result. Omit for a capability with one operation."
                },
                "type": {"type": "string", "minLength": 1, "maxLength": 512},
                "offset": {"type": ["integer", "null"], "minimum": 0, "maximum": 1000000},
                "limit": {"type": ["integer", "null"], "minimum": 1, "maximum": 128}
            },
            "required": ["loadedReference", "type"],
            "additionalProperties": false
        }),
    );
    let execute = broker_definition(
        AI_CAPABILITY_EXECUTE_TOOL_ID,
        "graphql_capabilities_execute",
        "Execute one operation of a previously loaded exact capability. Use only argument and selection paths its signature and expanded types admit: flatten argument leaves into name/value entries with dotted paths, and omit optional fields you do not need. When a result carries a continuation handle, fetch the next page with loadedReference, operation and continuation only. A mutation whose description requires approval is not run by this call: it waits for that approval. A subscription waits for one event: send observation within its described bounds, with an optional condition on a selected field.",
        index_fingerprint,
        json!({
            "type": "object",
            "properties": {
                "loadedReference": {
                    "type": "string", "minLength": 64, "maxLength": 64,
                    "description": "Exact loadedReference returned by the matching describe call."
                },
                "operation": {
                    "type": ["string", "null"], "minLength": 1, "maxLength": 256,
                    "description": "Operation of an entity capability, from its describe result. Omit for a capability with one operation."
                },
                "arguments": {
                    "type": "array", "maxItems": AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES,
                    "description": "Optional root arguments of the signature: one name/value entry per supplied scalar leaf, named by its dotted public path, for example where.status.eq.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {
                                "type": "string", "minLength": 1, "maxLength": 256,
                                "description": "Exact dotted public argument path admitted by the signature."
                            },
                            "value": {
                                "type": ["string", "integer", "number", "boolean", "null"],
                                "description": "Scalar value for the exact argument path."
                            }
                        },
                        "required": ["name", "value"],
                        "additionalProperties": false
                    }
                },
                "selections": {
                    "type": "array", "maxItems": 256, "uniqueItems": true,
                    "description": "One or more exact dotted scalar paths from the select type and its select.<path> expansions. Required except with continuation, and empty for a capability with a fixed result.",
                    "items": {"type": "string", "maxLength": 512}
                },
                "relationshipArguments": {
                    "type": "array", "maxItems": 64,
                    "description": "Optional arguments of a selected relationship path, as listed by its select type. Omit when none applies.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "minLength": 1, "maxLength": 512},
                            "arguments": {
                                "type": "array", "maxItems": AI_FIXED_BROKER_MAXIMUM_ARGUMENT_LEAVES,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "name": {"type": "string", "minLength": 1, "maxLength": 256},
                                        "value": {"type": ["string", "integer", "number", "boolean", "null"]}
                                    },
                                    "required": ["name", "value"],
                                    "additionalProperties": false
                                }
                            }
                        },
                        "required": ["path", "arguments"],
                        "additionalProperties": false
                    }
                },
                "relationshipMaximumItems": {
                    "type": "array", "maxItems": 64,
                    "description": "Optional bounds of selected relationship paths whose select type lists maximumItems. Omit otherwise.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "minLength": 1, "maxLength": 512},
                            "maximumItems": {"type": "integer", "minimum": 1, "maximum": 10000}
                        },
                        "required": ["path", "maximumItems"],
                        "additionalProperties": false
                    }
                },
                "maximumItems": {
                    "type": ["integer", "null"], "minimum": 1, "maximum": 10000,
                    "description": "Root result bound. Supply a positive value when the operation lists maximumItems; otherwise omit it."
                },
                "continuation": {
                    "type": ["string", "null"], "minLength": 64, "maxLength": 64,
                    "description": "Continuation handle from the previous page of this loadedReference and operation. With it, send no arguments, selections, relationship options or maximumItems: the server repeats the same query for the next page."
                },
                "observation": {
                    "type": "object",
                    "properties": {
                        "timeoutSeconds": {"type": "integer", "minimum": 1},
                        "maximumEvents": {"type": "integer", "minimum": 1},
                        "condition": {
                            "type": "object",
                            "properties": {
                                "field": {"type": "string"},
                                "operator": {"type": "string"},
                                "value": {"type": ["string", "integer", "number", "boolean", "null"]}
                            },
                            "required": ["field", "operator", "value"],
                            "additionalProperties": false
                        }
                    },
                    "required": ["timeoutSeconds", "maximumEvents"],
                    "additionalProperties": false
                }
            },
            "required": ["loadedReference"],
            "additionalProperties": false
        }),
    );
    vec![discover, browse, describe, describe_type, execute]
}

fn broker_definition(
    tool_id: &str,
    provider_name: &str,
    description: &str,
    index_fingerprint: Option<&str>,
    parameters: serde_json::Value,
) -> ModelToolDefinition {
    let fingerprint = match index_fingerprint {
        Some(index_fingerprint) => hash_json(&json!({
            "version": 1,
            "tool_id": tool_id,
            "index_fingerprint": index_fingerprint,
            "parameters": parameters.clone(),
        })),
        None => hash_json(&json!({
            "version": 2,
            "tool_id": tool_id,
            "broker_version": AI_CAPABILITY_BROKER_VERSION,
            "parameters": parameters.clone(),
        })),
    };
    ModelToolDefinition {
        tool_id: tool_id.to_owned(),
        provider_name: provider_name.to_owned(),
        fingerprint,
        description: description.to_owned(),
        parameters,
        strict: true,
        defer_loading: false,
    }
}

/// Returns the five frozen fixed-broker definitions: discover, browse,
/// describe, describe-type and execute.
///
/// The definitions are crate-authored and deterministic: a host installs them
/// verbatim and cannot widen, rename, or re-fingerprint the broker surface.
/// They depend only on [`AI_CAPABILITY_BROKER_VERSION`] and never on a
/// catalogue or schema fingerprint, so they are identical before and after any
/// catalogue change.
pub fn capability_broker_definitions() -> Vec<ModelToolDefinition> {
    fixed_broker_definitions()
}

pub(crate) fn is_broker_surface_definition(definition: &ModelToolDefinition) -> bool {
    static FIXED: std::sync::LazyLock<Vec<ModelToolDefinition>> =
        std::sync::LazyLock::new(fixed_broker_definitions);
    if FIXED.contains(definition) {
        return true;
    }
    if definition.tool_id != AI_CAPABILITY_DISCOVER_TOOL_ID
        || !crate::valid_sha256(&definition.fingerprint)
    {
        return false;
    }
    // The client-deferred plan checks the exact index-bound fingerprint.
    // This boundary verifies that only the crate-owned broker shape is offered.
    let mut discovery = discovery_definition(None);
    discovery.fingerprint.clone_from(&definition.fingerprint);
    &discovery == definition
}

/// Derives one deterministic bounded provider alias for a capability ID.
///
/// Provider function names are limited to 64 bytes of `[A-Za-z0-9_-]`. The
/// alias substitutes unsafe bytes and, when truncation is required, appends a
/// stable short digest of the complete identifier, so two distinct
/// capabilities can never collide on one alias. The alias is a naming
/// convention only and grants nothing.
pub fn capability_provider_alias(tool_id: &AiToolId) -> String {
    let sanitized = tool_id
        .as_str()
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-') {
                char::from(byte)
            } else {
                '_'
            }
        })
        .collect::<String>();
    if sanitized.len() <= 64 {
        return sanitized;
    }
    let digest = hex::encode(Sha256::digest(tool_id.as_str().as_bytes()));
    format!("{}_{}", &sanitized[..47], &digest[..16])
}
