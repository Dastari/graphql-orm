use sha2::{Digest, Sha256};

use crate::{AiToolOperationKind, ToolExecutionError, ToolGraphqlRequest};

// Recheck the actual transport document and selected operation at both
// issuance and execution. A matching contract hash alone cannot bind mutable
// request.document or request.operation_name fields.
pub(super) fn request_matches_operation(
    request: &ToolGraphqlRequest,
    kind: AiToolOperationKind,
) -> bool {
    if request.contract.document_hash != stable_text_hash(&request.document)
        || request.operation_name != request.contract.operation_name
    {
        return false;
    }
    if graphql_orm_ai_tool_profiles::validate_graphql_document_nesting_depth(&request.document)
        .is_err()
    {
        return false;
    }
    let Ok(document) = async_graphql_parser::parse_query(&request.document) else {
        return false;
    };
    let selected = document
        .operations
        .iter()
        .find(|(name, _)| name.is_some_and(|name| name.as_str() == request.operation_name));
    matches!(selected.map(|(_, operation)| operation.node.ty),
        Some(async_graphql_parser::types::OperationType::Query) if kind == AiToolOperationKind::Query)
        || matches!(selected.map(|(_, operation)| operation.node.ty),
            Some(async_graphql_parser::types::OperationType::Mutation) if kind == AiToolOperationKind::Mutation)
}

pub(super) fn canonical_json_hash(value: &serde_json::Value) -> Result<String, ToolExecutionError> {
    Ok(graphql_orm_ai_tool_profiles::canonical_json_hash(value))
}

pub(super) fn stable_text_hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(super) fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}
