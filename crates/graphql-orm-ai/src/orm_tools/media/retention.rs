//! Disclosure source retention, provider cursor binding, and delivery fencing.

use crate::tool_media::RetainedToolResultSource;
use crate::{
    AiEgressManifest, AiError, AiRunLease, AiSourceTrust, AiToolDescriptor,
    AiToolExecutionProvenance, AiToolResultDisclosureContext, AiToolResultDisclosurePurpose,
    DataClassification,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::support::{canonical_json_hash, classification_value, protection_context};
use super::super::types::AiApplicationToolCallContext;
use super::references::extract_references;

pub(in crate::orm_tools) struct RetainedDisclosure {
    pub(in crate::orm_tools) protected_result: serde_json::Value,
    pub(in crate::orm_tools) protected_source: serde_json::Value,
}

impl OrmAiApplicationToolCallService {
    pub(crate) async fn record_current_source_decision(
        &self,
        manifest: &AiEgressManifest,
        decision: &crate::AiEgressDecision,
    ) -> Result<(), AiError> {
        self.egress_audit.record(manifest, decision).await
    }

    pub(crate) async fn validate_delivery_fence(&self, lease: &AiRunLease) -> Result<(), AiError> {
        self.run_service.validate_tool_disclosure_fence(lease).await
    }

    pub(in crate::orm_tools) async fn bind_original_provider_cursor(
        &self,
        lease: &AiRunLease,
        provenance: Option<AiToolExecutionProvenance>,
    ) -> Result<Option<AiToolExecutionProvenance>, AiError> {
        let Some(provenance) = provenance else {
            return Ok(None);
        };
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        let fingerprint = if let Some(binding_id) = provenance.provider_session_binding_id() {
            let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
                self.run_service.custody_database(),
                &binding_id,
            )
            .await
            .map_err(|_| AiError::PersistenceFailed)?
            .ok_or(AiError::Conflict)?;
            if binding.session_id != lease.session_id().0
                || binding.state != "claimed"
                || binding.claimed_run_id != Some(lease.run_id().0)
                || binding.claimed_attempt_id != Some(lease.attempt_id())
                || binding.claimed_run_lease_generation != Some(lease.lease_generation())
                || binding
                    .claim_expires_at
                    .is_none_or(|expiry| expiry <= self.clock.now().unix_timestamp())
                || binding.provider_profile_id != provenance.provider_profile_id()
                || binding.registration_fingerprint
                    != provenance
                        .provider_registration_fingerprint()
                        .ok_or(AiError::Conflict)?
            {
                return Err(AiError::Conflict);
            }
            Some(binding.cursor_fingerprint)
        } else {
            None
        };
        match fingerprint {
            Some(fingerprint) => provenance
                .with_provider_cursor_fingerprint(fingerprint)
                .map(Some),
            None => Ok(Some(provenance)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_tools) async fn retain_disclosure_source(
        &self,
        lease: &AiRunLease,
        descriptor: &AiToolDescriptor,
        provenance: &AiToolExecutionProvenance,
        call_context: &AiApplicationToolCallContext,
        policy: &crate::AiContentProtectionPolicy,
        output: &serde_json::Value,
        disclosure_fingerprint: &str,
        classification: DataClassification,
        trust: AiSourceTrust,
    ) -> Result<RetainedDisclosure, AiError> {
        // Custody of the actual completed output is separate from fresh disclosure access.
        // The owning write below still requires the exact live executing effect lease.
        let protected_result = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    provenance.tool_call_id().0,
                    "protected_result",
                    &call_context.scope,
                ),
                output.clone(),
            )
            .await?;
        self.run_service
            .retain_tool_effect_output(lease, provenance, protected_result.clone())
            .await?;
        self.current_access(lease, &call_context.scope).await?;
        let images = extract_references(
            descriptor,
            output,
            self.clock.now().unix_timestamp_nanos() / 1_000_000,
        )?;
        let provider_cursor_fingerprint =
            provenance.provider_cursor_fingerprint().map(str::to_owned);
        if provenance.provider_session_binding_id().is_some()
            != provider_cursor_fingerprint.is_some()
        {
            return Err(AiError::Conflict);
        }
        let source = RetainedToolResultSource {
            format_version: 1,
            execution: provenance.clone(),
            principal: lease.principal_reference().clone(),
            scope: call_context.scope.clone(),
            result_sha256: canonical_json_hash(output)?,
            disclosure_fingerprint: disclosure_fingerprint.to_owned(),
            classification,
            trust,
            delegation_reference: call_context.delegation_reference.clone(),
            images,
            provider_cursor_fingerprint: provider_cursor_fingerprint.clone(),
            effect_attempt_id: lease.attempt_id(),
            effect_lease_generation: lease.lease_generation(),
        };
        let source_context = AiToolResultDisclosureContext::from_retained(
            source.clone(),
            lease,
            AiToolResultDisclosurePurpose::ToolResult,
        )?;
        let image_count =
            i64::try_from(source_context.images().len()).map_err(|_| AiError::PersistenceFailed)?;
        let protected_source = self
            .protect(
                policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    provenance.tool_call_id().0,
                    "protected_result_source",
                    &call_context.scope,
                ),
                serde_json::to_value(source).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        self.run_service
            .retain_tool_result_source(
                lease,
                provenance.tool_call_id(),
                protected_result.clone(),
                protected_source.clone(),
                provenance.clone(),
                source_context.source_reference(),
                classification_value(classification).to_owned(),
                image_count,
                provider_cursor_fingerprint,
            )
            .await?;
        Ok(RetainedDisclosure {
            protected_result,
            protected_source,
        })
    }
}
