//! Provider session setup, run interruption/close lifecycle, and background jobs.

use crate::{
    ModelRequest, ProviderBackgroundBinding, ProviderBackgroundObservation,
    ProviderBackgroundRetrievalBinding, ProviderBackgroundRetrievalContext,
    ProviderBackgroundSubmission, ProviderError, ProviderKind, ProviderRequestContext,
};

use super::types::AiRuntime;

impl AiRuntime {
    pub(crate) async fn create_empty_provider_session(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if !self.start_gate.is_ready() || descriptor.provider_kind() != provider_kind {
            return Err(ProviderError::Rejected);
        }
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
        provider
            .capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        provider
            .create_empty_session(binding, descriptor, request)
            .await
    }

    pub(crate) async fn discard_empty_provider_session(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind || descriptor.provider_kind() != provider_kind
        {
            return Err(ProviderError::Rejected);
        }
        provider
            .discard_empty_session(binding, descriptor, cursor)
            .await
    }

    /// Interrupts one exact run-scoped provider resource after the caller has
    /// observed authoritative durable cancellation or lease loss.
    ///
    /// Ordinary stateless providers return an inert `NotActive` outcome. This
    /// method deliberately remains available while the runtime start gate is
    /// closing so managed shutdown can still terminate local process trees.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the registered kind is absent/mismatched
    /// or bounded interruption fails.
    pub async fn interrupt_provider_run(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<crate::AiProviderRunInterruptOutcome, ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        provider.interrupt_run(binding).await
    }

    /// Closes one exact run-scoped provider resource.
    ///
    /// The reason is process lifecycle metadata and cannot alter the durable
    /// run state. Close remains callable after the runtime start gate closes.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the registered kind is absent/mismatched
    /// or bounded resource shutdown cannot be confirmed.
    pub async fn close_provider_run(
        &self,
        provider_kind: &ProviderKind,
        binding: &crate::AiProviderRunBinding,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<crate::AiProviderRunCloseOutcome, ProviderError> {
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        provider.close_run(binding, reason).await
    }

    /// Requests interruption from every registered adapter for one exact run.
    ///
    /// Request-scoped adapters return `NotActive`; a stateful adapter may own
    /// an exact process or provider thread for the binding. Every adapter is
    /// visited even if an earlier adapter reports an error, so a configuration
    /// fault cannot suppress cleanup of a later local process.
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn interrupt_all_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<u64, ProviderError> {
        self.interrupt_provider_runs(binding)
            .await
            .map(|(requested, _)| requested)
    }

    /// Requests interruption and reports the aggregate settlement proof.
    ///
    /// This is the proof-carrying counterpart to
    /// [`Self::interrupt_all_provider_runs`]. It visits the same complete
    /// adapter set, but returns what those adapters proved rather than the
    /// count that accepted the request. Aggregation is fail-closed: one adapter
    /// that merely acknowledged keeps the whole result
    /// [`crate::AiRunInterruptSettlement::RequestedUnsettled`], and settlement
    /// still needs the caller's durable evidence through
    /// [`crate::AiRunInterruptSettlement::with_durable_turn_evidence`].
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn interrupt_all_provider_runs_with_settlement(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<crate::AiRunInterruptSettlement, ProviderError> {
        self.interrupt_provider_runs(binding)
            .await
            .map(|(_, settlement)| settlement)
    }

    async fn interrupt_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
    ) -> Result<(u64, crate::AiRunInterruptSettlement), ProviderError> {
        let mut requested = 0_u64;
        let mut settlement = crate::AiRunInterruptSettlement::NotActive;
        let mut first_error = None;
        for (kind, provider) in &self.providers {
            if provider.provider_kind() != *kind {
                first_error.get_or_insert_with(|| {
                    ProviderError::InvalidConfiguration(
                        "provider registry kind mismatch".to_owned(),
                    )
                });
                continue;
            }
            match provider.interrupt_run(binding).await {
                Ok(outcome) => {
                    if matches!(
                        outcome,
                        crate::AiProviderRunInterruptOutcome::Requested
                            | crate::AiProviderRunInterruptOutcome::RequestedSettled
                    ) {
                        requested = requested.saturating_add(1);
                    }
                    settlement = settlement.fold_provider_outcome(outcome);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok((requested, settlement)), Err)
    }

    /// Closes every registered adapter resource for one exact run binding.
    ///
    /// This is the terminal cleanup counterpart to
    /// [`Self::interrupt_all_provider_runs`]. Every adapter is visited and a
    /// stateful adapter must retain its synchronous kill-on-drop fallback.
    ///
    /// # Errors
    ///
    /// Returns the first non-sensitive provider error after attempting every
    /// registered adapter.
    pub async fn close_all_provider_runs(
        &self,
        binding: &crate::AiProviderRunBinding,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<u64, ProviderError> {
        let mut closed = 0_u64;
        let mut first_error = None;
        for (kind, provider) in &self.providers {
            if provider.provider_kind() != *kind {
                first_error.get_or_insert_with(|| {
                    ProviderError::InvalidConfiguration(
                        "provider registry kind mismatch".to_owned(),
                    )
                });
                continue;
            }
            match provider.close_run(binding, reason).await {
                Ok(crate::AiProviderRunCloseOutcome::Closed) => {
                    closed = closed.saturating_add(1);
                }
                Ok(crate::AiProviderRunCloseOutcome::NotActive) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(closed), Err)
    }

    /// Starts a registered provider background response after runtime,
    /// capability, budget, and exact egress validation.
    ///
    /// Entity references permanently use unavailable markers because this
    /// API has no rehydrated run principal. The ORM background-submission
    /// service resolves references after rehydrating and authorizing the run.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the runtime is closed, the provider is
    /// absent or mismatched, background processing is unsupported, or any
    /// request proof fails closed.
    pub async fn submit_provider_background(
        &self,
        provider_kind: &ProviderKind,
        request: ModelRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        self.submit_provider_background_request(provider_kind, request.into(), context, binding)
            .await
    }

    pub(crate) async fn submit_provider_background_request(
        &self,
        provider_kind: &ProviderKind,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        let request = dispatch.request();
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
        let capabilities = provider.capabilities();
        capabilities.validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        if !capabilities.background {
            return Err(ProviderError::Unsupported);
        }
        provider.submit_background(dispatch, context, binding).await
    }

    /// Retrieves one exactly bound provider background response after runtime,
    /// capability, and current egress validation.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the runtime is closed, the provider is
    /// absent or mismatched, background processing is unsupported, or the
    /// exact retrieval proof fails closed.
    pub async fn retrieve_provider_background(
        &self,
        provider_kind: &ProviderKind,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        if !self.start_gate.is_ready() {
            return Err(ProviderError::InvalidConfiguration(
                "AI runtime is not ready".to_owned(),
            ));
        }
        let provider = self
            .providers
            .get(provider_kind)
            .ok_or(ProviderError::Unsupported)?;
        if provider.provider_kind() != *provider_kind {
            return Err(ProviderError::InvalidConfiguration(
                "provider registry kind mismatch".to_owned(),
            ));
        }
        if !provider.capabilities().background {
            return Err(ProviderError::Unsupported);
        }
        provider.retrieve_background(binding, context).await
    }
}
