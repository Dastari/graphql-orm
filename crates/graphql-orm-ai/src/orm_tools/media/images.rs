//! Retained tool image authorization and fenced image reopening.

use crate::{
    AiEgressCapability, AiEgressManifest, AiError, AiResolvedToolImage, AiRunLease, AiToolCallId,
    AiToolResultDisclosureContext, AiToolResultDisclosurePurpose,
};

use super::super::application::OrmAiApplicationToolCallService;

impl OrmAiApplicationToolCallService {
    pub(crate) async fn authorize_tool_images(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        tool_manifest: &AiEgressManifest,
    ) -> Result<Vec<AiResolvedToolImage>, AiError> {
        let context = self
            .reopen_tool_result_source(lease, id, AiToolResultDisclosurePurpose::ToolResult)
            .await?;
        if tool_manifest.capability != AiEgressCapability::ToolResult
            || tool_manifest.sources != vec![context.data_source()]
            || tool_manifest.scope != *context.scope()
            || tool_manifest.session_id != Some(lease.session_id())
            || tool_manifest.run_id != Some(lease.run_id())
        {
            return Err(AiError::Conflict);
        }
        // Revalidate text/tree disclosure too: authorization may have changed after effect retention.
        let text_decision = self
            .runtime
            .authorize_tool_source_egress(
                lease.principal_reference(),
                tool_manifest,
                std::slice::from_ref(&context),
            )
            .await?;
        self.egress_audit
            .record(tool_manifest, &text_decision)
            .await?;
        text_decision.authorize(tool_manifest)?;
        self.authorize_retained_image_analysis(lease, &context, tool_manifest)
            .await
    }

    pub(crate) async fn authorize_retained_image_analysis(
        &self,
        lease: &AiRunLease,
        context: &AiToolResultDisclosureContext,
        source_manifest: &AiEgressManifest,
    ) -> Result<Vec<AiResolvedToolImage>, AiError> {
        let images = self.reopen_tool_images(lease, context).await?;
        if images.is_empty() {
            return Ok(images);
        }
        let mut manifest = source_manifest.clone();
        manifest.capability = AiEgressCapability::ImageAnalysis;
        manifest.attachment_count =
            u32::try_from(images.len()).map_err(|_| AiError::EgressDenied)?;
        manifest.sources = images
            .iter()
            .map(|image| image.reference().egress_source(context, image.byte_count()))
            .collect();
        // Inline base64 expands exact bytes by 4/3; include MIME/data URI and typed frame overhead.
        manifest.estimated_bytes = images
            .iter()
            .try_fold(0_u64, |sum, image| {
                sum.checked_add(image.byte_count().div_ceil(3).checked_mul(4)?)?
                    .checked_add(image.reference().mime().len() as u64 + 128)
            })
            .ok_or(AiError::EgressDenied)?;
        let decision = self
            .runtime
            .authorize_tool_source_egress(
                lease.principal_reference(),
                &manifest,
                std::slice::from_ref(context),
            )
            .await?;
        self.egress_audit.record(&manifest, &decision).await?;
        decision.authorize(&manifest)?;
        self.current_access(lease, context.scope()).await?;
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        Ok(images)
    }

    pub(crate) async fn reopen_tool_images(
        &self,
        lease: &AiRunLease,
        context: &AiToolResultDisclosureContext,
    ) -> Result<Vec<AiResolvedToolImage>, AiError> {
        self.run_service
            .validate_tool_disclosure_fence(lease)
            .await?;
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptors()
            .find(|descriptor| {
                descriptor.fingerprint == context.execution_provenance().tool_fingerprint()
            })
            .ok_or(AiError::Forbidden)?;
        if context.images().is_empty() {
            return Ok(Vec::new());
        }
        let policy = descriptor.result_media.as_ref().ok_or(AiError::Forbidden)?;
        crate::tool_media::validate_image_reference_batch(context.images(), policy.limits())?;
        let resolver = self.runtime.tool_media_resolver(policy.resolver_id())?;
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_millis(policy.limits().maximum_resolution_ms());
        let operation = async {
            let mut images = Vec::with_capacity(context.images().len());
            let mut bytes = 0_u64;
            for reference in context.images() {
                if std::time::Instant::now() >= deadline {
                    return Err(AiError::ToolExecutionFailed);
                }
                self.run_service
                    .validate_tool_disclosure_fence(lease)
                    .await?;
                let principal = self.current_access(lease, context.scope()).await?;
                let now = i64::try_from(self.clock.now().unix_timestamp_nanos() / 1_000_000)
                    .map_err(|_| AiError::Conflict)?;
                reference.validate_at(policy.limits(), now)?;
                let image = resolver
                    .resolve_for_provider(&principal, descriptor, context, reference)
                    .await?;
                if std::time::Instant::now() >= deadline {
                    return Err(AiError::ToolExecutionFailed);
                }
                if image.reference() != reference {
                    return Err(AiError::Conflict);
                }
                let now = i64::try_from(self.clock.now().unix_timestamp_nanos() / 1_000_000)
                    .map_err(|_| AiError::Conflict)?;
                image.validate_policy(policy.resolver_id(), policy.limits(), now)?;
                bytes = bytes
                    .checked_add(image.byte_count())
                    .ok_or(AiError::Forbidden)?;
                if bytes > policy.limits().maximum_raw_bytes() {
                    return Err(AiError::Forbidden);
                }
                self.current_access(lease, context.scope()).await?;
                self.run_service
                    .validate_tool_disclosure_fence(lease)
                    .await?;
                if std::time::Instant::now() >= deadline {
                    return Err(AiError::ToolExecutionFailed);
                }
                images.push(image);
            }
            Ok(images)
        };
        tokio::time::timeout(
            std::time::Duration::from_millis(policy.limits().maximum_resolution_ms()),
            Box::pin(operation),
        )
        .await
        .map_err(|_| AiError::ToolExecutionFailed)?
    }
}
