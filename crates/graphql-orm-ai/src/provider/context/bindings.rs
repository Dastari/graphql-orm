use std::sync::Arc;

use crate::provider::{ModelInputBlock, ModelRequest, ProviderError};
use crate::{
    AiEgressManifest, AiError, AiProviderAttachmentRequest, AiResolvedProviderAttachment,
    AuthorizedEgress,
};

use super::types::{AuthorizedProviderTransfer, ProviderRequestContext};

impl ProviderRequestContext {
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

    pub(crate) fn with_usage_details_channel(
        mut self,
        channel: super::types::UsageDetailsChannel,
    ) -> Self {
        self.usage_details = Some(channel);
        self
    }

    #[cfg(any(feature = "provider-claude-code", feature = "provider-antigravity-acp"))]
    pub(crate) fn usage_details_channel(&self) -> Option<super::types::UsageDetailsChannel> {
        self.usage_details.clone()
    }

    #[cfg(feature = "provider-antigravity-acp")]
    pub(crate) fn model_inference_scope(&self) -> Option<&crate::AiScope> {
        let mut scopes = self.transfers.iter().filter_map(|transfer| {
            (transfer.manifest.capability == crate::AiEgressCapability::ModelInference)
                .then_some(&transfer.manifest.scope)
        });
        let first = scopes.next()?;
        if scopes.any(|scope| scope != first) {
            return None;
        }
        Some(first)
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
}
