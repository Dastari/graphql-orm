use std::sync::Arc;

use async_trait::async_trait;

use super::{
    AiProviderDispatchOutcome, ModelRequest, ProviderAdapterId, ProviderBackgroundBinding,
    ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundSubmission, ProviderCapabilities,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream, ProviderRequestContext,
};

/// Provider-neutral adapter.
#[async_trait]
pub trait AiProvider: Send + Sync {
    /// Identity under which a runtime registers and routes to this adapter.
    ///
    /// Return [`ProviderAdapterId::for_kind`] when this is the only adapter of
    /// its provider kind, and [`ProviderAdapterId::for_profile`] when it serves
    /// one provider profile and other adapters of the same kind can be
    /// registered beside it. The value must never change during the lifetime
    /// of the adapter; a changed identity is refused. An adapter that wraps
    /// another adapter returns the wrapped adapter's identity.
    fn adapter_id(&self) -> ProviderAdapterId;

    /// Adapter/model capabilities used before routing.
    fn capabilities(&self) -> ProviderCapabilities;

    /// Whether this adapter revalidates protected tool sources after queueing and immediately
    /// before every actual text/image delivery. The default refuses declared Restricted/media
    /// effects and protected retained history; ordinary text is unchanged. Returning true must
    /// include both `ProviderDynamicToolResponder::authorize_delivery` and the owning request
    /// context's current source guard, preserved across any host process queue.
    fn supports_tool_result_source_delivery(&self) -> bool {
        false
    }

    /// Whether this adapter has a reviewed typed image tool-result transport. The compatibility
    /// default denies media-required effects before application execution; JSON references are
    /// never treated as image content.
    fn supports_tool_result_images(&self) -> bool {
        false
    }

    /// Whether every turn of a retained provider session reuses the exact tool surface frozen
    /// when the session was registered, so a bound turn never resends tool definitions.
    ///
    /// Returning true lets a classified task-context continuation whose budget reservation
    /// covers only the per-turn share (`conservative_provider_egress_tokens` minus
    /// `conservative_provider_tool_surface_tokens`) run through
    /// `AiProviderCallExecutor::execute_with_provider_session`. Only an adapter whose bound
    /// turns reject any definition differing from the registration may return true. It grants
    /// no egress authority: the sealed model-inference manifest still covers the whole surface.
    /// The default is false.
    fn freezes_session_tool_surface(&self) -> bool {
        false
    }

    /// Preflights the immutable media/text ceiling against this adapter's actual typed frame
    /// contract before an effect is admitted. The compatibility default refuses the policy.
    fn supports_tool_result_image_policy(&self, _descriptor: &crate::AiToolDescriptor) -> bool {
        false
    }

    /// Starts a streaming request. The context can only be constructed from an
    /// allowed exact egress decision.
    ///
    /// `request` pairs the handle-only [`ModelRequest`] with what its entity
    /// references resolved to for this one dispatch. An adapter validates,
    /// hashes and logs [`crate::ModelDispatchRequest::request`], and passes
    /// the value of every [`ModelInputBlock::Json`] it serializes through
    /// [`crate::ModelDispatchReferences::wire_json`]. It must not copy
    /// resolved data into anything that outlives the call.
    ///
    /// [`ModelInputBlock::Json`]: super::ModelInputBlock::Json
    async fn stream(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError>;

    /// Performs adapter-owned validation and local preparation before the
    /// transport boundary. The default is empty for compatibility; reviewed
    /// external adapters override it for their complete local validation.
    /// The request holds entity-reference handles only.
    async fn prepare_dispatch(
        &self,
        _request: &ModelRequest,
        _context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Dispatches one locally validated request with an explicit uncertainty
    /// boundary.
    ///
    /// The compatibility default is conservative: legacy adapter errors may
    /// have followed dispatch. Reviewed adapters should override this method
    /// to report deterministic local validation as
    /// [`AiProviderDispatchOutcome::RejectedBeforeDispatch`].
    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        if let Err(error) = context.authorize_tool_source_delivery().await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        match self.stream(request, context).await {
            Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
            Err(error) => AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error),
        }
    }

    /// Starts a streaming request with a coordinator-owned in-flight
    /// application-tool responder.
    ///
    /// The default rejects every request containing application tools. An
    /// adapter may override this only for a reviewed provider-native protocol
    /// that cannot execute the tool itself and cannot access application
    /// credentials. Tool-free requests continue through [`Self::stream`].
    async fn stream_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let _ = responder;
        if !request.request().tools.is_empty() {
            return Err(ProviderError::Unsupported);
        }
        self.stream(request, context).await
    }

    /// Dispatches a request with the coordinator-owned dynamic-tool responder
    /// and an explicit uncertainty boundary.
    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        if let Err(error) = context.authorize_tool_source_delivery().await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        match self
            .stream_with_dynamic_tools(request, context, responder)
            .await
        {
            Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
            Err(error) => AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error),
        }
    }

    /// Interrupts one exact run-scoped provider resource.
    ///
    /// The default is inert for ordinary request-scoped adapters. This signal
    /// contains no cancellation authority; the caller must first observe the
    /// authoritative durable cancellation or lease-loss fence.
    ///
    /// An adapter reports
    /// [`AiProviderRunInterruptOutcome::RequestedSettled`] only when it can
    /// prove, for the exact interrupted turn, that the provider acknowledged
    /// the interrupt, that no dynamic tool call is unresolved, and that the
    /// interrupted partial turn is discarded from the provider payload, the
    /// provider's durable thread artifact, and the model's later context. An
    /// adapter that cannot prove all three keeps
    /// [`AiProviderRunInterruptOutcome::Requested`], which fails closed to
    /// invalidating the retained thread.
    ///
    /// [`AiProviderRunInterruptOutcome::RequestedSettled`]: crate::AiProviderRunInterruptOutcome::RequestedSettled
    /// [`AiProviderRunInterruptOutcome::Requested`]: crate::AiProviderRunInterruptOutcome::Requested
    async fn interrupt_run(
        &self,
        _binding: &crate::AiProviderRunBinding,
    ) -> Result<crate::AiProviderRunInterruptOutcome, ProviderError> {
        Ok(crate::AiProviderRunInterruptOutcome::NotActive)
    }

    /// Closes one exact run-scoped provider resource.
    ///
    /// The default is inert for ordinary request-scoped adapters. The reason
    /// is lifecycle metadata only and cannot alter the durable run outcome.
    async fn close_run(
        &self,
        _binding: &crate::AiProviderRunBinding,
        _reason: crate::AiProviderRunCloseReason,
    ) -> Result<crate::AiProviderRunCloseOutcome, ProviderError> {
        Ok(crate::AiProviderRunCloseOutcome::NotActive)
    }

    /// Creates one provider-retained session containing no business content.
    ///
    /// The default is unavailable. A caller must durably protect and bind the
    /// returned cursor before sending instructions or user content. The
    /// request is supplied only so an adapter can bind immutable model and
    /// reviewed tool definitions required by its thread protocol; it must not
    /// transmit request instructions or input during creation.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when empty-session creation is
    /// unsupported or the exact run, descriptor, model, or reviewed tool
    /// binding cannot be honored.
    async fn create_empty_session(
        &self,
        _binding: &crate::AiProviderRunBinding,
        _descriptor: &crate::AiProviderSessionDescriptor,
        _request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Deletes an empty cursor whose durable bind failed.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when the exact empty session
    /// cannot be deleted or confirmed absent.
    async fn discard_empty_session(
        &self,
        _binding: &crate::AiProviderRunBinding,
        _descriptor: &crate::AiProviderSessionDescriptor,
        _cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Starts provider background processing for one exactly bound request.
    ///
    /// The default is fail-closed. Implementations must return only a bounded,
    /// content-free acknowledgement and must embed the exact opaque binding
    /// so a later reconciler can reject swapped responses.
    async fn submit_background(
        &self,
        _request: crate::ModelDispatchRequest,
        _context: ProviderRequestContext,
        _binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    /// Retrieves one exact provider background response under a fresh egress
    /// proof.
    ///
    /// The default is fail-closed. Implementations must use only their fixed
    /// registered destination and the opaque bound response reference. They
    /// must return bounded normalized output, never raw provider JSON.
    async fn retrieve_background(
        &self,
        _binding: ProviderBackgroundRetrievalBinding,
        _context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        Err(ProviderError::Unsupported)
    }
}
