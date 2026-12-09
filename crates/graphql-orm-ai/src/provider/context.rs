use std::collections::BTreeSet;
use std::sync::Arc;

use time::OffsetDateTime;

use crate::{
    AiBudgetReservationId, AiEgressCapability, AiEgressManifest, AiError,
    AiProviderAttachmentRequest, AiResolvedProviderAttachment, AiRunId, AiSessionId,
    AuthorizedBudgetReservation, AuthorizedEgress,
};

use super::{
    AiProvider, ModelBuiltinTool, ModelContinuationMode, ModelInputBlock, ModelRequest,
    ProviderError, ProviderKind, native_approved_outcome_hash, tool_result_egress_bytes,
};

/// Manifest retention value required before a provider adapter may retain a
/// response for stateful continuation.
pub const AI_EGRESS_RETENTION_PROVIDER_RESPONSE: &str = "provider_response";

/// One exact egress manifest paired with its unforgeable allow proof.
#[derive(Clone, Debug)]
struct AuthorizedProviderTransfer {
    manifest: AiEgressManifest,
    proof: AuthorizedEgress,
}

pub(crate) const CONTEXT_COMPACTION_PURPOSE: &str = "context_compaction";

/// Safe context accompanying a provider call.
///
/// Fields are private so an authorized manifest cannot be swapped after this
/// context is created. Provider adapters must call [`Self::validate_request`]
/// immediately before transport egress.
#[derive(Clone, Debug)]
pub struct ProviderRequestContext {
    session_id: AiSessionId,
    run_id: AiRunId,
    run_binding: Option<crate::AiProviderRunBinding>,
    provider_session: Option<crate::AiOpenedProviderSession>,
    correlation_id: String,
    budget: AuthorizedBudgetReservation,
    transfers: Vec<AuthorizedProviderTransfer>,
    compaction_admitted: bool,
    compaction_admission: Option<Box<crate::runtime::CompactionDispatchAdmission>>,
    resolved_attachments: Vec<AiResolvedProviderAttachment>,
    retained_tool_images: Vec<crate::AiResolvedToolImage>,
    static_offering_reset_receipt:
        Option<Arc<crate::provider_session::AiStaticOfferingResetReceipt>>,
    tool_source_delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
}

impl ProviderRequestContext {
    /// Creates a context with its required model-inference transfer.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::EgressDenied`] when proof, session, or run does not
    /// match the manifest exactly.
    pub fn new(
        session_id: AiSessionId,
        run_id: AiRunId,
        correlation_id: impl Into<String>,
        budget: AuthorizedBudgetReservation,
        manifest: AiEgressManifest,
        proof: AuthorizedEgress,
    ) -> Result<Self, AiError> {
        Self {
            session_id,
            run_id,
            run_binding: None,
            provider_session: None,
            correlation_id: correlation_id.into(),
            budget,
            transfers: Vec::new(),
            compaction_admitted: false,
            compaction_admission: None,
            resolved_attachments: Vec::new(),
            retained_tool_images: Vec::new(),
            static_offering_reset_receipt: None,
            tool_source_delivery: None,
        }
        .with_authorized_transfer(manifest, proof)
    }

    /// Actual protected original image pixels reopened by the owning SDK source loader after
    /// atomic budget admission. Adapters send these as genuine image input parts for continuation
    /// or history, never base64 result text. The getter grants no resource/execution authority and
    /// does not renew capture, action or retention deadlines. Current delivery revalidation remains
    /// mandatory immediately before transport.
    pub fn retained_tool_result_images(&self) -> &[crate::AiResolvedToolImage] {
        &self.retained_tool_images
    }
    pub(crate) fn with_retained_tool_result_images(
        mut self,
        images: Vec<crate::AiResolvedToolImage>,
    ) -> Result<Self, AiError> {
        let bytes = images
            .iter()
            .try_fold(0_u64, |sum, image| sum.checked_add(image.byte_count()))
            .ok_or(AiError::ResultBudgetExceeded)?;
        let pixels = images
            .iter()
            .try_fold(0_u64, |sum, image| {
                sum.checked_add(
                    u64::from(image.reference().width())
                        .checked_mul(u64::from(image.reference().height()))?,
                )
            })
            .ok_or(AiError::ResultBudgetExceeded)?;
        if images.len() > 4 || bytes > 16 * 1024 * 1024 || pixels > 16_000_000 {
            return Err(AiError::ResultBudgetExceeded);
        }
        self.retained_tool_images = images;
        Ok(self)
    }
    pub(crate) fn tool_source_delivery_check(
        &self,
    ) -> Option<Arc<crate::provider_calls::ToolSourceDelivery>> {
        self.tool_source_delivery.clone()
    }

    /// Revalidates protected retained sources under the current owning principal/grant/resource
    /// and uncancelled fence after adapter preparation/queueing and immediately before transport.
    /// Ordinary contexts have no additional source allowance or callback. Protected callbacks
    /// are privately derived from actual admitted owner records; JSON/source markers cannot
    /// install them. Adapters must await this along with `validate_request` before each disclosure.
    ///
    /// # Errors
    /// Returns a safe provider error for unavailable/revoked/expired/cancelled source content.
    pub async fn authorize_tool_source_delivery(&self) -> Result<(), ProviderError> {
        if let Some(delivery) = &self.tool_source_delivery {
            delivery.authorize().await?;
        }
        Ok(())
    }
    pub(crate) fn with_tool_source_delivery(
        mut self,
        delivery: Option<Arc<crate::provider_calls::ToolSourceDelivery>>,
    ) -> Self {
        self.tool_source_delivery = delivery;
        self
    }

    pub(crate) fn set_compaction_admission(
        &mut self,
        admission: crate::runtime::CompactionDispatchAdmission,
    ) {
        self.compaction_admitted = true;
        self.compaction_admission = Some(Box::new(admission));
    }

    pub(crate) async fn authorize_runtime_dispatch(
        &mut self,
        provider: &Arc<dyn AiProvider>,
    ) -> Result<(), ProviderError> {
        self.authorize_tool_source_delivery().await?;
        if self.compaction_admitted {
            // Check after all other asynchronous authorization, using the exact adapter
            // that will receive the request. The proof is never handed to the adapter.
            self.compaction_admission
                .take()
                .ok_or(ProviderError::EgressDenied)?
                .verify(provider)
                .await?;
        }
        #[cfg(not(any(feature = "sqlite", feature = "postgres", feature = "_mssql")))]
        let _ = provider;
        Ok(())
    }

    /// Adds a separately authorized built-in or attachment transfer.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::EgressDenied`] for a mismatched proof/session/run.
    pub fn with_authorized_transfer(
        mut self,
        manifest: AiEgressManifest,
        proof: AuthorizedEgress,
    ) -> Result<Self, AiError> {
        if manifest.session_id != Some(self.session_id)
            || manifest.run_id != Some(self.run_id)
            || manifest.stable_hash() != proof.manifest_hash()
        {
            return Err(AiError::EgressDenied);
        }
        self.transfers
            .push(AuthorizedProviderTransfer { manifest, proof });
        Ok(self)
    }

    /// Installs the exact current provider-run fence identity.
    ///
    /// The binding enables a stateful adapter to isolate and interrupt its
    /// run-scoped resource. It grants no provider, egress, budget, tool,
    /// cancellation, or persistence authority.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Conflict`] unless the binding belongs to this exact
    /// request session and run.
    pub(crate) fn with_run_binding(
        mut self,
        binding: crate::AiProviderRunBinding,
    ) -> Result<Self, AiError> {
        if binding.session_id() != self.session_id || binding.run_id() != self.run_id {
            return Err(AiError::Conflict);
        }
        self.run_binding = Some(binding);
        Ok(self)
    }

    /// Installs one freshly opened retained provider session for this exact
    /// request fence.
    pub(crate) fn with_provider_session(
        mut self,
        session: crate::AiOpenedProviderSession,
    ) -> Result<Self, AiError> {
        let binding = self.run_binding.ok_or(AiError::Conflict)?;
        let claim = session.claim();
        if claim.session_id() != binding.session_id()
            || claim.run_id() != binding.run_id()
            || claim.attempt_id() != binding.attempt_id()
            || claim.run_lease_generation() != binding.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        self.provider_session = Some(session);
        Ok(self)
    }

    pub(crate) fn with_static_offering_reset_receipt(
        mut self,
        receipt: Arc<crate::provider_session::AiStaticOfferingResetReceipt>,
    ) -> Result<Self, AiError> {
        let binding = self.run_binding.ok_or(AiError::Conflict)?;
        if receipt.session_id != binding.session_id()
            || receipt.run_id != binding.run_id()
            || receipt.attempt_id != binding.attempt_id()
            || receipt.lease_generation != binding.lease_generation()
            || self.provider_session.as_ref().is_none_or(|session| {
                session.cursor().fingerprint() != receipt.replacement_cursor_fingerprint
            })
        {
            return Err(AiError::Conflict);
        }
        self.static_offering_reset_receipt = Some(receipt);
        Ok(self)
    }

    /// Installs exact reopened attachment payloads for this provider request.
    ///
    /// Callers must obtain these values from a trusted
    /// [`crate::AiProviderAttachmentResolver`] under a freshly rehydrated
    /// principal. This method validates exact request coverage but does not
    /// itself perform authorization or storage access.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] unless every attachment block
    /// has exactly one matching resolved payload and there are no extras.
    pub fn with_resolved_attachments(
        mut self,
        request: &ModelRequest,
        resolved: Vec<AiResolvedProviderAttachment>,
    ) -> Result<Self, ProviderError> {
        let expected = request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            .map(AiProviderAttachmentRequest::try_from)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ProviderError::InvalidRequest)?;
        if expected.len() != resolved.len()
            || expected
                .iter()
                .any(|request| !resolved.iter().any(|item| item.request() == request))
        {
            return Err(ProviderError::InvalidRequest);
        }
        self.resolved_attachments = resolved;
        Ok(self)
    }

    /// Returns exact reopened bytes for one attachment request.
    ///
    /// The returned payload was installed by the provider executor after
    /// current-principal resolution. Adapters must use it only for the current
    /// request transport and must not log, persist, or cache its bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::EgressDenied`] when the exact attachment was
    /// not freshly resolved into this request context.
    pub fn resolved_attachment(
        &self,
        request: &AiProviderAttachmentRequest,
    ) -> Result<&AiResolvedProviderAttachment, ProviderError> {
        self.resolved_attachments
            .iter()
            .find(|attachment| attachment.request() == request)
            .ok_or(ProviderError::EgressDenied)
    }

    /// Session ID.
    pub fn session_id(&self) -> AiSessionId {
        self.session_id
    }

    /// Run ID.
    pub fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact current run-scoped provider resource binding, when installed.
    ///
    /// This identity grants no provider transport, interruption, egress,
    /// budget, tool, cancellation, or persistence authority.
    pub const fn run_binding(&self) -> Option<crate::AiProviderRunBinding> {
        self.run_binding
    }

    /// Freshly authorized retained provider session for this exact request.
    pub fn provider_session(&self) -> Option<&crate::AiOpenedProviderSession> {
        self.provider_session.as_ref()
    }

    /// Correlation ID.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    /// Decision IDs suitable for redacted audit linkage.
    pub fn egress_decision_ids(&self) -> impl Iterator<Item = crate::AiEgressDecisionId> + '_ {
        self.transfers
            .iter()
            .map(|transfer| transfer.proof.decision_id())
    }

    /// Budget reservation identifier suitable for usage/audit linkage.
    pub fn budget_reservation_id(&self) -> AiBudgetReservationId {
        self.budget.reservation_id()
    }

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

    /// Proves that every authorized transfer for this request is bound to one
    /// exact deployment-owned provider profile.
    ///
    /// Stateful or locally registered adapters must call this in addition to
    /// [`Self::validate_request`] before selecting an executable, endpoint, or
    /// retained provider resource. This prevents an authorization decision for
    /// one profile from being replayed through another profile that happens to
    /// share a provider kind and model name.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::EgressDenied`] when the profile identifier is
    /// malformed, no transfer exists, or any authorized transfer is bound to a
    /// different provider kind, model, or profile.
    pub fn validate_provider_profile(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        provider_profile_id: &str,
    ) -> Result<(), ProviderError> {
        if provider_profile_id.trim().is_empty()
            || provider_profile_id.len() > 512
            || provider_profile_id
                .bytes()
                .any(|byte| byte.is_ascii_control())
            || self.transfers.is_empty()
            || self.transfers.iter().any(|transfer| {
                transfer.manifest.provider_kind != provider_kind.as_str()
                    || transfer.manifest.model != request.model
                    || transfer.manifest.provider_profile_id != provider_profile_id
                    || transfer.manifest.stable_hash() != transfer.proof.manifest_hash()
            })
        {
            return Err(ProviderError::EgressDenied);
        }
        Ok(())
    }

    #[cfg(any(
        feature = "provider-openai-core",
        feature = "provider-xai-core",
        feature = "provider-openai-compatible-core"
    ))]
    pub(crate) fn permits_retained_response(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
    ) -> bool {
        let mut matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                matched = true;
                if transfer.manifest.retention != AI_EGRESS_RETENTION_PROVIDER_RESPONSE {
                    return false;
                }
            }
        }
        matched
    }

    #[cfg(feature = "provider-openai-core")]
    pub(crate) fn permits_background_response(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        provider_profile_id: &str,
    ) -> bool {
        !self.transfers.is_empty()
            && self.transfers.iter().all(|transfer| {
                transfer.manifest.provider_kind == provider_kind.as_str()
                    && transfer.manifest.provider_profile_id == provider_profile_id
                    && transfer.manifest.model == request.model
                    && transfer.manifest.retention == AI_EGRESS_RETENTION_PROVIDER_RESPONSE
                    && transfer.manifest.stable_hash() == transfer.proof.manifest_hash()
            })
    }

    /// Whether every model/tool transfer for this provider and model names
    /// `destination`, with at least one model-inference transfer.
    #[cfg(any(feature = "provider-anthropic-core", feature = "provider-ollama-core"))]
    pub(crate) fn permits_destination(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        destination: &str,
    ) -> bool {
        let mut inference_matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                if transfer.manifest.destination != destination {
                    return false;
                }
                inference_matched |=
                    transfer.manifest.capability == AiEgressCapability::ModelInference;
            }
        }
        inference_matched
    }

    #[cfg(any(
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    ))]
    pub(crate) fn permits_profile_destination_retention(
        &self,
        provider_kind: &ProviderKind,
        request: &ModelRequest,
        profile_id: &str,
        destination: &str,
        retention: &str,
    ) -> bool {
        let mut inference_matched = false;
        for transfer in &self.transfers {
            if transfer.manifest.provider_kind == provider_kind.as_str()
                && transfer.manifest.model == request.model
            {
                if transfer.manifest.provider_profile_id != profile_id
                    || transfer.manifest.destination != destination
                    || transfer.manifest.retention != retention
                {
                    return false;
                }
                inference_matched |=
                    transfer.manifest.capability == AiEgressCapability::ModelInference;
            }
        }
        inference_matched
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
