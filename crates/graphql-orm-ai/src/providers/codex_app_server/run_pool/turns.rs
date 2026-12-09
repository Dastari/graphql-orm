use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::super::constants::provider_timeout_error;
use super::super::registration::AiCodexAppServerRegistration;
use super::super::turn_input::AiCodexAppServerDispatchTurn;
use super::bound_turns::{opened_session_matches, retained_session_matches_effort};
use super::dynamic_tool_counter::DynamicToolCallCounter;
use super::pool::AiCodexAppServerRunPool;
use crate::{
    AiProviderRunBinding, AiProviderRunCloseReason, ProviderDynamicToolResponder, ProviderError,
    ProviderEventStream,
};

impl AiCodexAppServerRunPool {
    /// Starts one fresh turn, reusing the exact run's existing process.
    ///
    /// This operation does not retain or resume a provider thread. It offers no
    /// application tools, and the returned stream remains subject to the
    /// ordinary provider executor's egress, budget, usage, and fence checks.
    ///
    /// # Errors
    ///
    /// Fails for invalid input, capacity exhaustion, a registration/model swap,
    /// a concurrent turn, the per-run turn ceiling, launch timeout, or process
    /// failure.
    pub(crate) async fn start_fresh_turn<'a>(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        input: impl Into<AiCodexAppServerDispatchTurn<'a>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = input.into();
        let input = dispatch.input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model() {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_dispatch_turn(dispatch, None, None),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }

    pub(crate) async fn start_retained_turn<'a>(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        input: impl Into<AiCodexAppServerDispatchTurn<'a>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = input.into();
        let input = dispatch.input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            || !opened_session_matches(binding, &registration, &session)
            || !retained_session_matches_effort(&registration, &session, input.reasoning_effort())
        {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_dispatch_turn(dispatch, Some(session), None),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }

    /// Starts one experimental dynamic-tool turn on the exact run process.
    ///
    /// The responder is coordinator-owned and is the only path by which a
    /// provider request can receive application data. Capacity, registration,
    /// concurrency, timeout, poisoning, and kill behavior are identical to a
    /// tool-free turn.
    pub(crate) async fn start_dynamic_turn<'a>(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        input: impl Into<AiCodexAppServerDispatchTurn<'a>>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = input.into();
        let input = dispatch.input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || input.tools().is_empty()
            || !registration.experimental_dynamic_tools()
        {
            return Err(ProviderError::Unsupported);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_dispatch_turn(dispatch, None, Some(responder)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }

    pub(crate) async fn start_retained_dynamic_turn<'a>(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        input: impl Into<AiCodexAppServerDispatchTurn<'a>>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = input.into();
        let input = dispatch.input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || input.tools().is_empty()
            || !registration.experimental_dynamic_tools()
            || session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            || !opened_session_matches(binding, &registration, &session)
            || !retained_session_matches_effort(&registration, &session, input.reasoning_effort())
        {
            return Err(ProviderError::Rejected);
        }
        let entry = self.entry(binding, registration).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited);
        }
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_dispatch_turn(dispatch, Some(session), Some(responder)),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error);
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error());
            }
        };
        self.guard_turn_stream(binding, entry, turn_deadline, stream)
    }
}
