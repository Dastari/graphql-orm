//! Pool operations that start fresh, bound and retained turns.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::StreamExt;

use super::dynamic_tool_counter::DynamicToolCallCounter;
use super::process::provider_timeout_error;
use super::registration::AiCodexAppServerRegistration;
use super::run_pool::{
    ActiveTurnGuard, AiCodexAppServerRunPool, EmptyThreadActivation, RunEntry, bound_turn_rejected,
    opened_session_matches, retained_session_matches_effort,
};
use super::turn_input::{AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput};
use crate::providers::admission::AdmissionRefusal;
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
    pub(crate) async fn start_fresh_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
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
        let stream =
            match tokio::time::timeout_at(turn_deadline, entry.process.start_fresh_turn(dispatch))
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
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    /// Starts the first tool-free turn directly on the exact newly bound empty
    /// thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if !input.tools().is_empty() {
            return Err(ProviderError::Rejected);
        }
        let entry = self
            .begin_bound_turn(binding, &registration, &session, input)
            .await?;
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_bound_turn(session, dispatch),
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

    /// Starts the first experimental dynamic-tool turn directly on the exact
    /// newly bound empty thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.tools().is_empty() || !registration.experimental_dynamic_tools() {
            return Err(ProviderError::Unsupported);
        }
        let entry = self
            .begin_bound_turn(binding, &registration, &session, input)
            .await?;
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_bound_dynamic_turn(session, dispatch, responder),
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

    async fn begin_bound_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: &AiCodexAppServerRegistration,
        session: &crate::AiOpenedProviderSession,
        input: &AiCodexAppServerTurnInput,
    ) -> Result<Arc<RunEntry>, ProviderError> {
        let input_instruction_fingerprint = input.instruction_fingerprint()?;
        if session.activation() != crate::AiProviderSessionActivation::NewlyBoundEmpty {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::ActivationNotNewlyBound,
            ));
        }
        if !opened_session_matches(binding, registration, session) {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::OpenedSessionMismatch,
            ));
        }
        if !retained_session_matches_effort(registration, session, input.reasoning_effort()) {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::ReasoningEffortMismatch,
            ));
        }
        if input.model() != registration.logical_model() {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::ModelMismatch,
            ));
        }
        let Some(entry) = self.inner.entries.lock().await.get(&binding).cloned() else {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::ProcessBindingMissing,
            ));
        };
        if entry.is_poisoned() {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::ProcessPoisoned,
            ));
        }
        if entry.registration_identity != registration.identity() {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::RegistrationIdentityMismatch,
            ));
        }
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(bound_turn_rejected(
                crate::AiProviderBoundTurnRejection::TurnAlreadyActive,
            ));
        }
        let activation_rejection = {
            let mut activation = entry.empty_thread.lock().await;
            match &*activation {
                EmptyThreadActivation::Available {
                    cursor_fingerprint,
                    bootstrap_fingerprint,
                    reasoning_effort,
                    dynamic_tools,
                    web_search,
                } => {
                    if cursor_fingerprint != &session.cursor().fingerprint() {
                        Some(crate::AiProviderBoundTurnRejection::CursorFingerprintMismatch)
                    } else if bootstrap_fingerprint != &input_instruction_fingerprint {
                        Some(crate::AiProviderBoundTurnRejection::BootstrapFingerprintMismatch)
                    } else if *reasoning_effort != input.reasoning_effort() {
                        Some(crate::AiProviderBoundTurnRejection::ReasoningEffortMismatch)
                    } else if dynamic_tools != input.tools()
                        || web_search.as_ref() != input.web_search()
                    {
                        Some(crate::AiProviderBoundTurnRejection::FrozenDefinitionMismatch)
                    } else {
                        *activation = EmptyThreadActivation::Consumed;
                        None
                    }
                }
                EmptyThreadActivation::Vacant
                | EmptyThreadActivation::Creating
                | EmptyThreadActivation::Consumed => {
                    Some(crate::AiProviderBoundTurnRejection::ActivationUnavailable)
                }
            }
        };
        if let Some(reason) = activation_rejection {
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(bound_turn_rejected(reason));
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(ProviderError::RateLimited);
        }
        Ok(entry)
    }

    pub(super) fn guard_turn_stream(
        &self,
        binding: AiProviderRunBinding,
        entry: Arc<RunEntry>,
        turn_deadline: tokio::time::Instant,
        stream: ProviderEventStream,
    ) -> Result<ProviderEventStream, ProviderError> {
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    pub(crate) async fn start_retained_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
    ) -> Result<ProviderEventStream, AdmissionRefusal> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
        input.validate()?;
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), input.reasoning_effort())?;
        if input.model() != registration.logical_model()
            || session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            || !opened_session_matches(binding, &registration, &session)
            || !retained_session_matches_effort(&registration, &session, input.reasoning_effort())
        {
            return Err(ProviderError::Rejected.into());
        }
        let entry = self.admit(binding, registration, true).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected.into());
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited.into());
        }
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry.process.start_retained_turn(session, dispatch),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error.into());
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error().into());
            }
        };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    /// Starts one experimental dynamic-tool turn on the exact run process.
    ///
    /// The responder is coordinator-owned and is the only path by which a
    /// provider request can receive application data. Capacity, registration,
    /// concurrency, timeout, poisoning, and kill behavior are identical to a
    /// tool-free turn.
    pub(crate) async fn start_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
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
            entry.process.start_dynamic_turn(dispatch, responder),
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
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }

    pub(crate) async fn start_retained_dynamic_turn(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        session: crate::AiOpenedProviderSession,
        dispatch: impl Into<AiCodexAppServerTurnDispatch>,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, AdmissionRefusal> {
        let dispatch = dispatch.into();
        let input = dispatch.turn_input();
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
            return Err(ProviderError::Rejected.into());
        }
        let entry = self.admit(binding, registration, true).await?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected.into());
        }
        let previous = entry.turn_count.fetch_add(1, Ordering::AcqRel);
        if previous >= self.inner.limits.maximum_turns_per_run {
            entry.turn_count.fetch_sub(1, Ordering::AcqRel);
            entry.turn_active.store(false, Ordering::Release);
            return Err(ProviderError::RateLimited.into());
        }
        let responder = DynamicToolCallCounter::wrap(&entry, responder);
        let turn_deadline = tokio::time::Instant::now() + self.inner.limits.turn_timeout;
        let stream = match tokio::time::timeout_at(
            turn_deadline,
            entry
                .process
                .start_retained_dynamic_turn(session, dispatch, responder),
        )
        .await
        {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(error.into());
            }
            Err(_) => {
                entry.turn_active.store(false, Ordering::Release);
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                return Err(provider_timeout_error().into());
            }
        };
        let guard = ActiveTurnGuard {
            entry,
            completed: false,
        };
        let pool = self.clone();
        Ok(Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut stream = stream;
            let turn_timeout = tokio::time::sleep_until(turn_deadline);
            tokio::pin!(turn_timeout);
            loop {
                let next = tokio::select! {
                    _ = &mut turn_timeout => {
                        pool.invalidate(
                            binding,
                            &guard.entry,
                            AiProviderRunCloseReason::ProtocolViolation,
                        ).await;
                        guard.completed = true;
                        Err(provider_timeout_error())
                    }
                    event = stream.next() => match event {
                        Some(Ok(event)) => Ok(Some(event)),
                        Some(Err(error)) => {
                            pool.invalidate(
                                binding,
                                &guard.entry,
                                AiProviderRunCloseReason::ProtocolViolation,
                            ).await;
                            guard.completed = true;
                            Err(error)
                        }
                        None => Ok(None),
                    }
                };
                match next? {
                    Some(event) => yield event,
                    None => {
                        guard.completed = true;
                        break;
                    }
                }
            }
        }))
    }
}
