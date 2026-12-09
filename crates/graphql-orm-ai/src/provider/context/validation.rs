use std::collections::BTreeSet;

use time::OffsetDateTime;

use crate::provider::{
    ModelBuiltinTool, ModelContinuationMode, ModelInputBlock, ModelRequest, ProviderError,
    ProviderKind, native_approved_outcome_hash, tool_result_egress_bytes,
};
use crate::{AiEgressCapability, AiProviderAttachmentRequest};

use super::{CONTEXT_COMPACTION_PURPOSE, ProviderRequestContext};

impl ProviderRequestContext {
    /// Validates that each request capability has a matching exact transfer.
    ///
    /// # Errors
    ///
    /// Returns a provider error for an invalid request, expired or insufficient
    /// budget proof, missing/mismatched egress proof, or unresolved attachment.
    pub fn validate_request(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
    ) -> Result<(), ProviderError> {
        request.validate()?;
        if !self.compaction_admitted
            && self.transfers.iter().any(|transfer| {
                transfer.manifest.capability == AiEgressCapability::ModelInference
                    && transfer.manifest.purpose == CONTEXT_COMPACTION_PURPOSE
            })
        {
            return Err(ProviderError::EgressDenied);
        }
        if !self.budget.matches(
            self.run_id,
            provider_kind,
            request,
            OffsetDateTime::now_utc(),
        ) {
            return Err(ProviderError::BudgetDenied);
        }
        let attachment_count = request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            .count() as u32;
        let attachment_count = attachment_count
            .checked_add(
                u32::try_from(self.retained_tool_images.len())
                    .map_err(|_| ProviderError::EgressDenied)?,
            )
            .ok_or(ProviderError::EgressDenied)?;
        let image_bytes = self
            .retained_tool_images
            .iter()
            .try_fold(0_u64, |sum, image| {
                sum.checked_add(image.byte_count().div_ceil(3).checked_mul(4)?)?
                    .checked_add(image.reference().mime().len() as u64 + 1024)
            })
            .ok_or(ProviderError::EgressDenied)?;
        let estimated_bytes = request.conservative_provider_egress_bytes(provider_kind)?;
        let inference_bytes = estimated_bytes
            .checked_add(image_bytes)
            .ok_or(ProviderError::EgressDenied)?;

        self.require_capability(
            provider_kind,
            request,
            AiEgressCapability::ModelInference,
            attachment_count,
            inference_bytes,
        )?;
        let reset_wrapper_hash = self
            .static_offering_reset_receipt
            .as_ref()
            .and_then(|receipt| {
                if request.input.is_empty()
                    || request.continuation.is_some()
                    || request.continuation_mode != ModelContinuationMode::ProviderRetained
                    || request.input[1..]
                        .iter()
                        .any(|input| !matches!(input, ModelInputBlock::Text { .. }))
                {
                    return None;
                }
                let Some(ModelInputBlock::Json { value }) = request.input.first() else {
                    return None;
                };
                native_approved_outcome_hash(value).filter(|hash| *hash == receipt.outcome_hash)
            });
        if let Some(wrapper_hash) = request
            .native_approved_outcome_hash()
            .or(reset_wrapper_hash)
        {
            let transfers = self
                .transfers
                .iter()
                .filter(|transfer| transfer.manifest.capability == AiEgressCapability::ToolResult)
                .collect::<Vec<_>>();
            let [transfer] = transfers.as_slice() else {
                return Err(ProviderError::EgressDenied);
            };
            let manifest = &transfer.manifest;
            let bytes = serde_json::to_vec(&request.input[0])
                .map_err(|_| ProviderError::InvalidRequest)?
                .len() as u64;
            if self.provider_session.is_none()
                || manifest.provider_kind != provider_kind.as_str()
                || manifest.model != request.model
                || manifest.stable_hash() != transfer.proof.manifest_hash()
                || manifest.estimated_bytes < bytes
                || manifest.sources.len() != 2
                || manifest
                    .sources
                    .iter()
                    .filter(|source| source.kind == "application_tool_result")
                    .count()
                    != 1
                || manifest
                    .sources
                    .iter()
                    .filter(|source| {
                        source.kind == "native_approved_outcome"
                            && source.reference == wrapper_hash
                            && source.trust == crate::AiSourceTrust::TrustedRuntime
                    })
                    .count()
                    != 1
            {
                return Err(ProviderError::EgressDenied);
            }
        } else {
            let mut tool_result_bytes = tool_result_egress_bytes(request);
            let tool_result_transfers = self
                .transfers
                .iter()
                .filter(|transfer| transfer.manifest.capability == AiEgressCapability::ToolResult)
                .collect::<Vec<_>>();
            let mut tool_result_hashes = BTreeSet::new();
            let mut tool_result_sources = BTreeSet::new();
            if tool_result_transfers.len() != tool_result_bytes.len()
                || tool_result_transfers.iter().any(|transfer| {
                    transfer.manifest.provider_kind != provider_kind.as_str()
                        || transfer.manifest.model != request.model
                        || transfer.manifest.stable_hash() != transfer.proof.manifest_hash()
                        || transfer.manifest.sources.len() != 1
                        || transfer.manifest.sources[0].kind != "application_tool_result"
                        || !tool_result_hashes.insert(transfer.manifest.stable_hash())
                        || !tool_result_sources
                            .insert(transfer.manifest.sources[0].reference.as_str())
                })
            {
                return Err(ProviderError::EgressDenied);
            }
            tool_result_bytes.sort_unstable();
            let mut transfer_capacities = tool_result_transfers
                .iter()
                .map(|transfer| transfer.manifest.estimated_bytes)
                .collect::<Vec<_>>();
            transfer_capacities.sort_unstable();
            if tool_result_bytes
                .iter()
                .zip(transfer_capacities)
                .any(|(required, capacity)| capacity < *required)
            {
                return Err(ProviderError::EgressDenied);
            }
        }
        for block in &request.input {
            match block {
                ModelInputBlock::Attachment { mime, .. } => {
                    let attachment_request = AiProviderAttachmentRequest::try_from(block)
                        .map_err(|_| ProviderError::InvalidRequest)?;
                    let capability = if mime.starts_with("image/") {
                        AiEgressCapability::ImageAnalysis
                    } else {
                        AiEgressCapability::ProviderFile
                    };
                    self.require_capability(
                        provider_kind,
                        request,
                        capability,
                        1,
                        estimated_bytes,
                    )?;
                    let exact_reference = block
                        .attachment_egress_reference()
                        .expect("matched attachment block");
                    if !self.transfers.iter().any(|transfer| {
                        transfer.manifest.provider_kind == provider_kind.as_str()
                            && transfer.manifest.model == request.model
                            && transfer.manifest.capability == capability
                            && transfer.manifest.sources.iter().any(|source| {
                                source.kind == "attachment"
                                    && source.reference == exact_reference
                                    && source.trust == crate::AiSourceTrust::UserProvided
                            })
                            && transfer.manifest.stable_hash() == transfer.proof.manifest_hash()
                    }) {
                        return Err(ProviderError::EgressDenied);
                    }
                    self.resolved_attachment(&attachment_request)?;
                }
                ModelInputBlock::ToolResult { .. } => {}
                ModelInputBlock::Text { .. } | ModelInputBlock::Json { .. } => {}
            }
        }
        for builtin in &request.builtin_tools {
            let capability = match builtin {
                ModelBuiltinTool::WebSearch { .. } => AiEgressCapability::WebSearch,
                ModelBuiltinTool::FileSearch { .. } => AiEgressCapability::ProviderFile,
                ModelBuiltinTool::CodeInterpreter => AiEgressCapability::CodeExecution,
                ModelBuiltinTool::ImageGeneration => AiEgressCapability::ImageGeneration,
            };
            self.require_capability(
                provider_kind,
                request,
                capability,
                attachment_count,
                estimated_bytes,
            )?;
        }
        Ok(())
    }

    fn require_capability(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        capability: AiEgressCapability,
        attachment_count: u32,
        estimated_bytes: u64,
    ) -> Result<(), ProviderError> {
        let allowed = self.transfers.iter().any(|transfer| {
            transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
                && transfer.manifest.capability == capability
                && transfer.manifest.attachment_count >= attachment_count
                && transfer.manifest.estimated_bytes >= estimated_bytes
                && transfer.manifest.stable_hash() == transfer.proof.manifest_hash()
        });
        if allowed {
            Ok(())
        } else {
            Err(ProviderError::EgressDenied)
        }
    }
}
