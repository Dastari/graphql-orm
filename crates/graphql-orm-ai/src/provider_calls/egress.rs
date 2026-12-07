//! Pre-transport attachment reopening and egress/source authorization proofs.

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use tokio::sync::Mutex;

use super::executor::AiProviderCallExecutor;
use super::plan::AiProviderCallPlan;
use super::tool_media::{retained_image_egress_bytes, validate_combined_media_batch};
use crate::orm_support::heap_future;
use crate::{
    AiEgressCapability, AiEgressManifest, AiError, AiProviderAttachmentRequest,
    AiProviderAttachmentResolver, AiResolvedProviderAttachment, AiRunLease, AiScope,
    ModelInputBlock, ModelRequest, ProviderRequestContext,
};

impl AiProviderCallExecutor {
    pub(super) async fn resolve_provider_attachments(
        &self,
        resolver: &dyn AiProviderAttachmentResolver,
        principal: &ResolvedPrincipal,
        lease: &AiRunLease,
        scope: &AiScope,
        request: &ModelRequest,
    ) -> Result<Vec<AiResolvedProviderAttachment>, AiError> {
        let attachment_requests = request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            .map(AiProviderAttachmentRequest::try_from)
            .collect::<Result<Vec<_>, _>>()?;
        if attachment_requests.len() > self.attachment_limits.maximum_attachments {
            return Err(AiError::InvalidInput(
                "provider attachment count exceeds deployment limit".to_owned(),
            ));
        }
        let mut total_bytes = 0_u64;
        let mut resolved = Vec::with_capacity(attachment_requests.len());
        for attachment in attachment_requests {
            if attachment.byte_count() > self.attachment_limits.maximum_attachment_bytes {
                return Err(AiError::InvalidInput(
                    "provider attachment exceeds deployment byte limit".to_owned(),
                ));
            }
            total_bytes = total_bytes
                .checked_add(attachment.byte_count())
                .ok_or_else(|| {
                    AiError::InvalidInput("provider attachment total overflow".to_owned())
                })?;
            if total_bytes > self.attachment_limits.maximum_total_bytes {
                return Err(AiError::InvalidInput(
                    "provider attachments exceed deployment total byte limit".to_owned(),
                ));
            }
            let item = resolver
                .resolve_for_provider(principal, lease.session_id(), scope, &attachment)
                .await?;
            if item.request() != &attachment {
                return Err(AiError::ReauthorizationFailed);
            }
            resolved.push(item);
        }
        Ok(resolved)
    }

    pub(super) async fn authorize_and_audit_transfers(
        &self,
        lease: &AiRunLease,
        plan: &AiProviderCallPlan,
        budget: crate::AuthorizedBudgetReservation,
        native_session_claim: Option<&Arc<Mutex<crate::AiProviderSessionClaim>>>,
    ) -> Result<(ProviderRequestContext, u64, Vec<AiEgressManifest>), AiError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            heap_future(|| {
                self.authorize_and_audit_transfers_inner(lease, plan, budget, native_session_claim)
            }),
        )
        .await
        .map_err(|_| {
            if native_session_claim.is_some() {
                AiError::PreTransportToolSourceUnavailable
            } else {
                AiError::ToolExecutionFailed
            }
        })?
    }

    async fn authorize_and_audit_transfers_inner(
        &self,
        lease: &AiRunLease,
        plan: &AiProviderCallPlan,
        budget: crate::AuthorizedBudgetReservation,
        native_session_claim: Option<&Arc<Mutex<crate::AiProviderSessionClaim>>>,
    ) -> Result<(ProviderRequestContext, u64, Vec<AiEgressManifest>), AiError> {
        let source_failure = |error| {
            if native_session_claim.is_some() {
                AiError::PreTransportToolSourceUnavailable
            } else {
                error
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut image_bytes = 0_u64;
        let mut image_count = 0_u64;
        let mut image_pixels = 0_u64;
        let mut image_sources = BTreeSet::new();
        let mut retained_images = Vec::new();
        let mut authorized = Vec::with_capacity(plan.transfers.len());
        for manifest in &plan.transfers {
            let mut sources = Vec::new();
            for source in &manifest.sources {
                if source.kind == "application_tool_result" && source.reference.starts_with("v2:") {
                    let service = self
                        .tool_result_source_service
                        .as_ref()
                        .ok_or(AiError::EgressDenied)?;
                    let id = crate::tool_media::source_call_hint(&source.reference)
                        .ok_or(AiError::EgressDenied)?;
                    let context = service
                        .reopen_tool_result_source(
                            lease,
                            crate::AiToolCallId(id),
                            crate::AiToolResultDisclosurePurpose::History,
                        )
                        .await
                        .map_err(source_failure)?;
                    if context.data_source() != *source {
                        return Err(AiError::EgressDenied);
                    }
                    let origin = context.execution_provenance();
                    let exact_output = plan.request.input.iter().any(|input| {
                        matches!(input, ModelInputBlock::ToolResult {call_id,tool_id,output}
                            if call_id == origin.provider_call_id()
                                && service.runtime().tool_catalog().descriptors().any(|descriptor|
                                    descriptor.id.as_str() == tool_id && descriptor.fingerprint == origin.tool_fingerprint())
                                && crate::orm_tools::canonical_json_hash(output).ok().as_deref() == Some(context.result_sha256()))
                    });
                    let exact_native_outcome = plan.native_reset_evidence.as_ref().is_some_and(|evidence| {
                        evidence.tool_call_id == id
                            && evidence.session_id == lease.session_id()
                            && evidence.run_id == lease.run_id()
                            && evidence.attempt_id == lease.attempt_id()
                            && evidence.lease_generation == lease.lease_generation()
                            && plan.request.input.iter().any(|input| {
                                matches!(input, ModelInputBlock::Json { value }
                                    if crate::provider::native_approved_outcome_hash(value).as_deref() == Some(evidence.outcome_hash.as_str())
                                        && crate::orm_tools::canonical_json_hash(&value["output"]).ok().as_deref() == Some(context.result_sha256()))
                            })
                    });
                    let exact_retained_cursor = if let Some(claim) = native_session_claim {
                        let claim = claim.lock().await;
                        if origin.provider_session_binding_id() == Some(claim.binding_id()) {
                            let binding = crate::orm_provider_session::AiProviderSessionBindingRecord::find_by_id(
                                service.run_service().custody_database(), &claim.binding_id()).await.map_err(|_| AiError::PersistenceFailed)?
                                .ok_or(AiError::Conflict)?;
                            context.original_provider_cursor_fingerprint()
                                == Some(binding.cursor_fingerprint.as_str())
                                && binding.claimed_run_id == Some(lease.run_id().0)
                                && binding.claimed_attempt_id == Some(lease.attempt_id())
                                && binding.claimed_run_lease_generation
                                    == Some(lease.lease_generation())
                                && binding.claim_generation == claim.binding_claim_generation()
                                && binding.state == "claimed"
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !exact_output && !exact_native_outcome && !exact_retained_cursor {
                        return Err(AiError::EgressDenied);
                    }
                    if manifest.capability == AiEgressCapability::ModelInference
                        && !context.images().is_empty()
                        && image_sources.insert(context.source_reference())
                    {
                        let images = tokio::time::timeout_at(
                            tokio::time::Instant::from_std(deadline),
                            service.authorize_retained_image_analysis(lease, &context, manifest),
                        )
                        .await
                        .map_err(|_| source_failure(AiError::ToolExecutionFailed))?
                        .map_err(source_failure)?;
                        image_count = image_count
                            .checked_add(images.len() as u64)
                            .ok_or(AiError::EgressDenied)?;
                        image_bytes = images
                            .iter()
                            .try_fold(image_bytes, |sum, image| {
                                sum.checked_add(image.byte_count())
                            })
                            .ok_or(AiError::EgressDenied)?;
                        image_pixels = images
                            .iter()
                            .try_fold(image_pixels, |sum, image| {
                                let reference = image.reference();
                                sum.checked_add(
                                    u64::from(reference.width()) * u64::from(reference.height()),
                                )
                            })
                            .ok_or(AiError::EgressDenied)?;
                        if image_count > 4
                            || image_count > plan.budget.estimate.image_units
                            || image_bytes > 16 * 1024 * 1024
                            || image_pixels > 16_000_000
                            || std::time::Instant::now() >= deadline
                        {
                            return Err(source_failure(AiError::EgressDenied));
                        }
                        retained_images.extend(images);
                    }
                    if !sources
                        .iter()
                        .any(|prior: &crate::AiToolResultDisclosureContext| {
                            prior.source_reference() == context.source_reference()
                        })
                    {
                        sources.push(context);
                    }
                }
            }
            // One effective inference proof covers the complete actual transport, including
            // reopened protected pixels. Separate source policies cannot split count/byte limits.
            let mut effective = manifest.clone();
            if manifest.capability == AiEgressCapability::ModelInference
                && !retained_images.is_empty()
            {
                validate_combined_media_batch(
                    &plan.request,
                    &retained_images,
                    self.attachment_limits,
                    plan.budget.estimate.image_units,
                )
                .map_err(source_failure)?;
                for source in &sources {
                    for image in &retained_images {
                        if source.images().contains(image.reference()) {
                            let reference =
                                image.reference().egress_source(source, image.byte_count());
                            if !effective.sources.contains(&reference) {
                                effective.sources.push(reference);
                            }
                        }
                    }
                }
                effective.attachment_count = u32::try_from(
                    plan.request
                        .input
                        .iter()
                        .filter(|input| matches!(input, ModelInputBlock::Attachment { .. }))
                        .count(),
                )
                .map_err(|_| AiError::EgressDenied)?
                .checked_add(
                    u32::try_from(retained_images.len()).map_err(|_| AiError::EgressDenied)?,
                )
                .ok_or(AiError::EgressDenied)?;
                effective.estimated_bytes = plan
                    .request
                    .conservative_provider_egress_bytes(&plan.provider_kind)
                    .map_err(|_| AiError::EgressDenied)?
                    .checked_add(
                        retained_image_egress_bytes(&retained_images)
                            .ok_or(AiError::EgressDenied)?,
                    )
                    .ok_or(AiError::EgressDenied)?;
            }
            let manifest = &effective;
            let decision = if sources.is_empty() {
                self.runtime
                    .authorize_egress(lease.principal_reference(), manifest)
                    .await?
            } else {
                self.runtime
                    .authorize_tool_source_egress(lease.principal_reference(), manifest, &sources)
                    .await
                    .map_err(source_failure)?
            };
            self.egress_audit.record(manifest, &decision).await?;
            let proof = match decision.authorize(manifest) {
                Ok(proof) => proof,
                Err(error)
                    if !sources.is_empty()
                        && native_session_claim.is_some()
                        && manifest.capability == AiEgressCapability::ModelInference =>
                {
                    // A normal current source-hook DENY is eligible for withholding only if the
                    // independently checked ordinary component still admits. General denials
                    // remain closed rather than being reclassified as unavailable history.
                    let ordinary =
                        crate::tool_media::ordinary_source_component(manifest, &sources)?;
                    let ordinary_decision = self
                        .runtime
                        .authorize_egress(lease.principal_reference(), &ordinary)
                        .await?;
                    self.egress_audit
                        .record(&ordinary, &ordinary_decision)
                        .await?;
                    ordinary_decision.authorize(&ordinary)?;
                    return Err(source_failure(error));
                }
                Err(error) => return Err(error),
            };
            authorized.push((manifest.clone(), proof));
        }
        let effective_transfers = authorized
            .iter()
            .map(|(manifest, _)| manifest.clone())
            .collect();
        let mut authorized = authorized.into_iter();
        let (inference_manifest, inference_proof) =
            authorized.next().ok_or(AiError::EgressDenied)?;
        let mut context = ProviderRequestContext::new(
            lease.session_id(),
            lease.run_id(),
            &plan.correlation_id,
            budget,
            inference_manifest,
            inference_proof,
        )?;
        for (manifest, proof) in authorized {
            context = context.with_authorized_transfer(manifest, proof)?;
        }
        if std::time::Instant::now() >= deadline {
            return Err(source_failure(AiError::ToolExecutionFailed));
        }
        Ok((
            context
                .with_run_binding(crate::AiProviderRunBinding::from_lease(lease)?)?
                .with_retained_tool_result_images(retained_images)
                .map_err(source_failure)?,
            image_bytes,
            effective_transfers,
        ))
    }
}
