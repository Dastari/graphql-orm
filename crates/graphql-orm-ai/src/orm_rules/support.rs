use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::AiScopePolicyRecord;
use crate::{AiError, AiRuleDeploymentLimits, AiScope, DataClassification, ToolMaturity};

pub(super) fn validate_hierarchy(
    hierarchy: &[AiScope],
    target: &AiScope,
    limits: &AiRuleDeploymentLimits,
) -> Result<(), AiError> {
    if hierarchy.is_empty()
        || hierarchy.len() > limits.maximum_hierarchy_depth()
        || hierarchy.last() != Some(target)
    {
        return Err(AiError::InvalidConfiguration(
            "invalid hierarchical rule lineage".to_owned(),
        ));
    }
    let mut identities = BTreeSet::new();
    for scope in hierarchy {
        validate_scope(scope)?;
        if !identities.insert(crate::ai_scope_key(scope))
            || match (&target.tenant_id, &scope.tenant_id) {
                (None, Some(_)) => true,
                (Some(target), Some(layer)) => target != layer,
                (None, None) | (Some(_), None) => false,
            }
        {
            return Err(AiError::Forbidden);
        }
    }
    Ok(())
}

pub(super) fn validate_record_identity(
    record: &AiScopePolicyRecord,
    scope: &AiScope,
) -> Result<(), OrmPublicError> {
    if record.id != rule_policy_id(scope)
        || record.scope_kind != scope.kind
        || record.scope_id != scope.id
        || record.tenant_id != scope.tenant_id
        || record.row_version < 0
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn validate_scope(scope: &AiScope) -> Result<(), AiError> {
    crate::rules::validate_rule_scope(scope)
        .map_err(|_| AiError::InvalidInput("invalid AI rule scope".to_owned()))
}

pub(super) fn rule_policy_id(scope: &AiScope) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/rule-policy/v1\0");
    hash.update(crate::ai_scope_key(scope).as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

pub(super) fn vec_to_unique_set<T: Ord>(
    values: Option<Vec<T>>,
) -> Result<Option<BTreeSet<T>>, AiError> {
    let Some(values) = values else {
        return Ok(None);
    };
    let original_len = values.len();
    let values = values.into_iter().collect::<BTreeSet<_>>();
    if values.len() != original_len {
        return Err(AiError::InvalidConfiguration(
            "duplicate stored hierarchical rule value".to_owned(),
        ));
    }
    Ok(Some(values))
}

pub(super) fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}

pub(super) fn maturity_value(value: ToolMaturity) -> &'static str {
    match value {
        ToolMaturity::ReadOnly => "read_only",
        ToolMaturity::ProposalOnly => "proposal_only",
        ToolMaturity::SupervisedWrite => "supervised_write",
        ToolMaturity::AutonomousWrite => "autonomous_write",
    }
}
