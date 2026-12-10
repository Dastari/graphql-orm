//! Egress manifest construction and persisted egress-allow audit validation for background retrieval.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};

use crate::persistence::AiEgressEventRecord;
use crate::{
    AI_EGRESS_RETENTION_PROVIDER_RESPONSE, AiDataSourceRef, AiDestinationTrust, AiEgressCapability,
    AiEgressManifest, AiError, AiSourceTrust, DataClassification,
    ProviderBackgroundRetrievalBinding, ProviderKind,
};

use super::super::graph::claim_scope;
use super::super::types::AiOpenAiBackgroundReconciliationClaim;
use super::service::OrmAiOpenAiBackgroundRetrievalService;

impl OrmAiOpenAiBackgroundRetrievalService {
    pub(super) fn retrieval_manifest(
        &self,
        claim: &AiOpenAiBackgroundReconciliationClaim,
    ) -> Result<AiEgressManifest, AiError> {
        let estimated_bytes = u64::try_from(claim.provider_response_id.len())
            .map_err(|_| AiError::InvalidConfiguration("response ID is too large".to_owned()))?;
        Ok(AiEgressManifest {
            provider_profile_id: self.route.provider_profile_id.clone(),
            provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
            model: claim.provider_model.clone(),
            destination: self.route.destination.clone(),
            destination_trust: AiDestinationTrust::ManagedProvider,
            capability: AiEgressCapability::ModelInference,
            scope: claim_scope(claim),
            session_id: Some(claim.session_id),
            run_id: Some(claim.run_id),
            sources: vec![AiDataSourceRef {
                kind: "provider_response".to_owned(),
                reference: ProviderBackgroundRetrievalBinding::source_reference(
                    claim.submission_id,
                    &claim.provider_response_id,
                ),
                classification: claim.original_maximum_classification,
                trust: AiSourceTrust::ExternalUntrusted,
            }],
            estimated_bytes,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: "background_response_retrieval".to_owned(),
            retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
            residency: self.route.residency.clone(),
            policy_version: self.route.policy_version.clone(),
            consent_reference: self.route.consent_reference.clone(),
        })
    }
}

pub(super) fn validate_retrieval_egress_record(
    record: &AiEgressEventRecord,
    manifest: &AiEgressManifest,
    decision: &crate::AiEgressDecision,
    expected_principal_subject: &str,
) -> Result<(), OrmPublicError> {
    if record.id != decision.id.0
        || record.run_id != manifest.run_id.map(|run_id| run_id.0)
        || record.principal_subject != decision.principal_subject
        || record.principal_subject != expected_principal_subject
        || record.scope_kind != manifest.scope.kind
        || record.scope_id != manifest.scope.id
        || record.manifest_hash != decision.manifest_hash
        || record.manifest_hash != manifest.stable_hash()
        || record.destination != manifest.destination
        || record.capability != "model_inference"
        || record.classification != classification_value(manifest.maximum_classification())
        || record.outcome != "allow"
        || record.reason_code != "allowed"
        || record.policy_version != decision.policy_version
        || u64::try_from(record.estimated_bytes).ok() != Some(manifest.estimated_bytes)
        || record.estimated_tokens != 0
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}
