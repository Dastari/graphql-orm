//! Provider streaming, request dispatch, dynamic tools, and entity-reference resolution.

use std::sync::Arc;

use crate::{
    AiToolId, ModelRequest, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

use super::types::AiRuntime;

impl AiRuntime {
    /// Calls a registered provider only after start readiness and exact egress
    /// authorization. Entity references permanently use unavailable markers,
    /// as in [`Self::dispatch_provider`].
    pub async fn stream_provider(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_provider(provider_kind, request, context)
            .await
        {
            crate::AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    /// Dispatches a provider request while preserving whether failure occurred
    /// before or after the transport uncertainty boundary.
    ///
    /// Entity references permanently use unavailable markers on this direct
    /// path because it has no rehydrated run principal. Use
    /// [`crate::AiProviderCallExecutor`] for current-principal resolution.
    pub async fn dispatch_provider(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
    ) -> crate::AiProviderDispatchOutcome {
        self.dispatch_provider_request(provider_kind, request.into(), context)
            .await
    }

    /// Builds the one value that may carry resolved reference data to a
    /// provider, for `principal`, now. Without a registry every reference
    /// becomes the unavailable marker.
    pub(crate) async fn resolve_dispatch_request(
        &self,
        principal: &agql_auth::AuthPrincipal,
        scope: &crate::AiScope,
        request: ModelRequest,
    ) -> crate::ModelDispatchRequest {
        crate::ModelDispatchRequest::resolve(
            self.entity_references.as_ref(),
            principal,
            scope,
            request,
        )
        .await
    }

    pub(super) fn validate_provider_tool_bindings(
        &self,
        request: &ModelRequest,
    ) -> Result<(), ProviderError> {
        for definition in &request.tools {
            self.tool_catalog
                .validate_offered_tool_binding(definition, self.tool_bridge.targets())
                .map_err(|_| ProviderError::Rejected)?;
        }
        Ok(())
    }

    pub(crate) async fn dispatch_provider_request(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        mut context: ProviderRequestContext,
    ) -> crate::AiProviderDispatchOutcome {
        let request = dispatch.request();
        let local = || {
            if !self.start_gate.is_ready() {
                return Err(ProviderError::InvalidConfiguration(
                    "AI runtime is not ready".to_owned(),
                ));
            }
            context.validate_request(provider_kind, request)?;
            self.validate_provider_tool_bindings(request)?;
            let provider = self
                .providers
                .get(provider_kind)
                .ok_or(ProviderError::Unsupported)?;
            if provider.provider_kind() != *provider_kind {
                return Err(ProviderError::InvalidConfiguration(
                    "provider registry kind mismatch".to_owned(),
                ));
            }
            if !context.retained_tool_result_images().is_empty()
                && (!provider.capabilities().image_input || !provider.supports_tool_result_images())
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            if context.tool_source_delivery_check().is_some()
                && !provider.supports_tool_result_source_delivery()
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            provider
                .capabilities()
                .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
            Ok(provider)
        };
        match local() {
            Ok(provider) => {
                if let Err(error) = context.authorize_runtime_dispatch(provider).await {
                    return crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
                }
                provider.dispatch(dispatch, context).await
            }
            Err(error) => crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        }
    }

    /// Calls a registered provider with a coordinator-owned in-flight dynamic
    /// application-tool responder.
    ///
    /// The responder is authority only for the exact current tool request and
    /// remains outside the provider process. Ordinary providers fail closed
    /// through their default implementation. Entity references permanently
    /// use unavailable markers, as in [`Self::dispatch_provider`].
    ///
    /// # Errors
    ///
    /// Returns a provider error for readiness, registration, egress, request,
    /// capability, or adapter failure.
    pub async fn stream_provider_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_provider_with_dynamic_tools(provider_kind, request, context, responder)
            .await
        {
            crate::AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | crate::AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    /// Dynamic-tool counterpart of [`Self::dispatch_provider`]. Entity
    /// references permanently use unavailable markers because the responder
    /// grants no run principal for inference.
    pub async fn dispatch_provider_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> crate::AiProviderDispatchOutcome {
        self.dispatch_provider_request_with_dynamic_tools(
            provider_kind,
            request.into(),
            context,
            responder,
        )
        .await
    }

    pub(crate) async fn dispatch_provider_request_with_dynamic_tools(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        mut context: ProviderRequestContext,
        responder: Arc<dyn crate::ProviderDynamicToolResponder>,
    ) -> crate::AiProviderDispatchOutcome {
        let request = dispatch.request();
        let local = || {
            if !self.start_gate.is_ready() {
                return Err(ProviderError::InvalidConfiguration(
                    "AI runtime is not ready".to_owned(),
                ));
            }
            context.validate_request(provider_kind, request)?;
            self.validate_provider_tool_bindings(request)?;
            let provider = self
                .providers
                .get(provider_kind)
                .ok_or(ProviderError::Unsupported)?;
            if provider.provider_kind() != *provider_kind {
                return Err(ProviderError::InvalidConfiguration(
                    "provider registry kind mismatch".to_owned(),
                ));
            }
            for definition in &request.tools {
                let id = AiToolId::parse(definition.tool_id.clone())
                    .map_err(|_| ProviderError::Rejected)?;
                if let Some(descriptor) = self.tool_catalog.descriptor(&id) {
                    // Admission of a declared protected result requires the actual adapter's
                    // final source guards before launch. The owning callback repeats this
                    // check before any effect; ordinary definitions need no media capability.
                    self.preflight_tool_result_media(descriptor, provider_kind)
                        .map_err(|_| ProviderError::Unsupported)?;
                }
            }
            if !context.retained_tool_result_images().is_empty()
                && (!provider.capabilities().image_input || !provider.supports_tool_result_images())
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            if context.tool_source_delivery_check().is_some()
                && !provider.supports_tool_result_source_delivery()
            {
                return Err(ProviderError::ToolSourceUnavailable);
            }
            provider
                .capabilities()
                .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
            Ok(provider)
        };
        match local() {
            Ok(provider) => {
                if let Err(error) = context.authorize_runtime_dispatch(provider).await {
                    return crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
                }
                provider
                    .dispatch_with_dynamic_tools(dispatch, context, responder)
                    .await
            }
            Err(error) => crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        }
    }
}
