//! Provider-facing dynamic tool callback and delivery-authorization boundary.

use async_trait::async_trait;

use super::super::result::AiProviderToolCall;
use super::execution::AiProviderDynamicToolOutcome;
use super::responder::DynamicToolResponder;
use crate::orm_support::heap_future;
use crate::{
    ModelInputBlock, ProviderDynamicToolCall, ProviderDynamicToolResponder,
    ProviderDynamicToolResult, ProviderError,
};

#[async_trait]
impl ProviderDynamicToolResponder for DynamicToolResponder {
    async fn respond(
        &self,
        call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        let tool_id = crate::AiToolId::parse(call.tool_id().to_owned())
            .map_err(|_| ProviderError::Rejected)?;
        heap_future(|| {
            self.respond_normalized(
                call.response_id().to_owned(),
                AiProviderToolCall {
                    call_id: call.call_id().to_owned(),
                    tool_id,
                    provider_name: call.provider_name().to_owned(),
                    tool_fingerprint: call.tool_fingerprint().to_owned(),
                    arguments: call.arguments().clone(),
                },
                false,
            )
        })
        .await
    }

    async fn authorize_delivery(
        &self,
        result: &ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        let _callback = self.callbacks.lock().await;
        let lease = self.lease.lock().await;
        let results = self.results.lock().await;
        let matches = results.iter().filter(|saved| matches!(saved.model_input(), Some(ModelInputBlock::ToolResult { call_id, tool_id, output }) if call_id == result.call_id() && tool_id == result.tool_id() && output == result.output())).collect::<Vec<_>>();
        let [saved] = matches.as_slice() else {
            return Err(ProviderError::Rejected);
        };
        let AiProviderDynamicToolOutcome::Application(application) = saved else {
            if result.images().is_empty() {
                return Ok(());
            }
            return Err(ProviderError::Rejected);
        };
        let manifest = application
            .egress_manifest()
            .ok_or(ProviderError::Rejected)?;
        let service = self.execution.tool_result_source_service();
        if let Some(service) = service {
            if !std::ptr::eq(self.runtime.as_ref(), service.runtime()) {
                return Err(ProviderError::Rejected);
            }
            service
                .validate_delivery_fence(&lease)
                .await
                .map_err(|_| ProviderError::Rejected)?;
            if manifest
                .sources
                .iter()
                .any(|source| source.reference.starts_with("v2:"))
            {
                let images = service
                    .authorize_tool_images(&lease, application.id(), manifest)
                    .await
                    .map_err(|_| ProviderError::Rejected)?;
                if images.len() != result.images().len()
                    || images.iter().zip(result.images()).any(|(fresh, prior)| {
                        fresh.reference() != prior.reference()
                            || fresh.resource() != prior.resource()
                            || fresh.bytes() != prior.bytes()
                    })
                {
                    return Err(ProviderError::Rejected);
                }
            } else if !result.images().is_empty() {
                return Err(ProviderError::Rejected);
            }
        } else if !result.images().is_empty() {
            return Err(ProviderError::Rejected);
        }
        if !manifest
            .sources
            .iter()
            .any(|source| source.reference.starts_with("v2:"))
        {
            self.runtime
                .authorize_egress(lease.principal_reference(), manifest)
                .await
                .map_err(|_| ProviderError::Rejected)?
                .authorize(manifest)
                .map_err(|_| ProviderError::Rejected)?;
        }
        Ok(())
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.respond_normalized(
            call.response_id().to_owned(),
            AiProviderToolCall {
                call_id: call.call_id().to_owned(),
                tool_id: crate::AiToolId::parse(call.tool_id().to_owned())
                    .map_err(|_| ProviderError::Rejected)?,
                provider_name: call.provider_name().to_owned(),
                tool_fingerprint: call.tool_fingerprint().to_owned(),
                arguments: call.rejected_arguments().clone(),
            },
            true,
        )
        .await
    }
}
