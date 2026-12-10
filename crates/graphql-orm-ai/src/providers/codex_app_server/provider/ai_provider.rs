use std::sync::Arc;

use async_trait::async_trait;

use super::super::constants::codex_dispatch_outcome;
use super::AiCodexAppServerProvider;
use crate::{
    AiProvider, AiProviderDispatchOutcome, AiProviderRunBinding, AiProviderRunCloseOutcome,
    AiProviderRunCloseReason, AiProviderRunInterruptOutcome, ModelRequest, ProviderCapabilities,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

#[async_trait]
impl AiProvider for AiCodexAppServerProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::LocalHarness
    }

    // Dynamic tools are installed once by `thread/start`; bound `turn/start` requests carry
    // none and are rejected with `FrozenDefinitionMismatch` unless they equal that set.
    fn freezes_session_tool_surface(&self) -> bool {
        self.registration.experimental_dynamic_tools()
    }

    fn supports_tool_result_images(&self) -> bool {
        self.supports_tool_result_images_inner()
    }

    fn supports_tool_result_source_delivery(&self) -> bool {
        self.supports_tool_result_source_delivery_inner()
    }

    fn supports_tool_result_image_policy(&self, descriptor: &crate::AiToolDescriptor) -> bool {
        self.supports_tool_result_image_policy_inner(descriptor)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities_inner()
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.stream_inner(dispatch, context).await
    }

    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        codex_dispatch_outcome(self.stream(request, context).await)
    }

    async fn stream_with_dynamic_tools(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.stream_with_dynamic_tools_inner(dispatch, context, responder)
            .await
    }

    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        codex_dispatch_outcome(
            self.stream_with_dynamic_tools(request, context, responder)
                .await,
        )
    }

    async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        self.pool.interrupt_run(binding).await
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        self.pool.close_run(binding, reason).await
    }

    async fn create_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        self.create_empty_session_inner(binding, descriptor, request)
            .await
    }

    async fn discard_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        self.discard_empty_session_inner(binding, descriptor, cursor)
            .await
    }
}
