//! Static brokered descriptors and disclosure fingerprints.
use super::*;

/// Resolves the registered descriptor of one brokered static tool.
///
/// The descriptor must still carry the exact fingerprint the broker
/// loaded, and must be an approval-free, read-only, idempotent
/// application query without result media and below `Restricted`. Those
/// are the tools whose ordinary read path needs neither a retained
/// disclosure source nor a media resolver, so the broker path applies the
/// same controls as offering the tool directly.
pub(super) fn brokered_static_descriptor<'a>(
    catalog: &'a crate::AiToolCatalog,
    tool_id: &AiToolId,
    expected_fingerprint: &str,
) -> Result<&'a crate::AiToolDescriptor, AiError> {
    let descriptor = catalog.descriptor(tool_id).ok_or(AiError::Forbidden)?;
    if descriptor.fingerprint != expected_fingerprint
        || descriptor.operation_kind != AiToolOperationKind::Query
        || descriptor.operation_domain != AiToolOperationDomain::Application
        || descriptor.maturity != ToolMaturity::ReadOnly
        || descriptor.risk != AiToolRisk::ReadOnly
        || descriptor.approval != AiApprovalRule::None
        || !descriptor.idempotent
        || descriptor.result_media.is_some()
        || descriptor.maximum_classification >= DataClassification::Restricted
    {
        return Err(AiError::Forbidden);
    }
    Ok(descriptor)
}

/// Plan schema describe returns for one brokered static tool: its reviewed
/// argument schema under `arguments`, and an empty `selections` list because
/// its document and result are fixed.
pub(super) fn brokered_static_plan_schema(
    descriptor: &crate::AiToolDescriptor,
) -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "arguments": descriptor.argument_schema,
            "selections": {
                "type": "array",
                "maxItems": 0,
                "description": "This capability returns a fixed result. Send an empty list.",
            },
        },
        "required": ["arguments", "selections"],
        "additionalProperties": false,
    })
}

pub(super) fn broker_disclosure_fingerprint(
    operation: crate::AiCapabilityBrokerOperation,
) -> String {
    hex::encode(Sha256::digest(match operation {
        crate::AiCapabilityBrokerOperation::Discover => {
            b"graphql-orm-ai/capability-broker-discover/v4".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Browse => {
            b"graphql-orm-ai/capability-broker-browse/v2".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Describe => {
            b"graphql-orm-ai/capability-broker-describe/v4".as_slice()
        }
        crate::AiCapabilityBrokerOperation::DescribeType => {
            b"graphql-orm-ai/capability-broker-describe-type/v1".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Execute => {
            b"graphql-orm-ai/capability-broker-execute/v1".as_slice()
        }
    }))
}

/// Contract of a continuable broker result: the query's own disclosure
/// schema plus the server-authored `continuation` member beside `data`.
pub(super) fn continuation_disclosure_fingerprint(query_disclosure_fingerprint: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/capability-broker-continuation/v1\0");
    digest.update(query_disclosure_fingerprint.as_bytes());
    hex::encode(digest.finalize())
}

/// Unchanged version 2 contract of client-deferred discovery results.
pub(super) fn client_deferred_discovery_disclosure_fingerprint() -> String {
    hex::encode(Sha256::digest(
        b"graphql-orm-ai/capability-broker-discover/v2",
    ))
}

pub(super) fn safe_failure_disclosure_fingerprint() -> String {
    hex::encode(Sha256::digest(
        b"graphql-orm-ai/application-tool-safe-failure/v1",
    ))
}

pub(super) const fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}

pub(super) const fn risk_value(value: AiToolRisk) -> &'static str {
    match value {
        AiToolRisk::ReadOnly => "read_only",
        AiToolRisk::Proposal => "proposal",
        AiToolRisk::LowRiskWrite => "low_risk_write",
        AiToolRisk::NonIdempotentWrite => "non_idempotent_write",
        AiToolRisk::HighImpact => "high_impact",
        AiToolRisk::Secret => "secret",
    }
}
