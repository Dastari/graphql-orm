use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::super::constants::provider_timeout_error;
use super::super::registration::AiCodexAppServerRegistration;
use super::super::turn_input::{AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput};
use super::dynamic_tool_counter::DynamicToolCallCounter;
use super::pool::{AiCodexAppServerRunPool, EmptyThreadActivation, RunEntry};
use crate::{
    AiProviderRunBinding, AiProviderRunCloseReason, ModelReasoningEffort,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
};

fn bound_turn_rejected(reason: crate::AiCodexBoundTurnRejection) -> ProviderError {
    ProviderError::NewlyBoundTurnRejected(reason)
}

pub(super) fn opened_session_matches(
    binding: AiProviderRunBinding,
    registration: &AiCodexAppServerRegistration,
    session: &crate::AiOpenedProviderSession,
) -> bool {
    session.claim().session_id() == binding.session_id()
        && session.claim().run_id() == binding.run_id()
        && session.claim().attempt_id() == binding.attempt_id()
        && session.claim().run_lease_generation() == binding.lease_generation()
        && session.claim().descriptor().provider_profile_id() == registration.provider_profile_id()
        && session.claim().descriptor().provider_model() == registration.logical_model()
        && registration.admits_provider_session_fingerprint(
            session.claim().descriptor().registration_fingerprint(),
        )
        && session.claim().descriptor().protocol_version() == registration.protocol_version()
        && binding.matches_principal_reference(&session.claim().principal_reference)
}

pub(in super::super) fn retained_session_matches_effort(
    registration: &AiCodexAppServerRegistration,
    session: &crate::AiOpenedProviderSession,
    effort: ModelReasoningEffort,
) -> bool {
    registration.admits_provider_session_effort(
        session.claim().descriptor().registration_fingerprint(),
        effort,
    )
}

impl AiCodexAppServerRunPool {
    /// Starts the first tool-free turn directly on the exact newly bound empty
    /// thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_turn<'a>(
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
        if !input.tools().is_empty() {
            return Err(ProviderError::Rejected);
        }
        let entry = self
            .begin_bound_turn(binding, &registration, &session, input)
            .await?;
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

    /// Starts the first experimental dynamic-tool turn directly on the exact
    /// newly bound empty thread without issuing `thread/resume`.
    pub(crate) async fn start_bound_dynamic_turn<'a>(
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
                crate::AiCodexBoundTurnRejection::ActivationNotNewlyBound,
            ));
        }
        if !opened_session_matches(binding, registration, session) {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::OpenedSessionMismatch,
            ));
        }
        if !retained_session_matches_effort(registration, session, input.reasoning_effort()) {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ReasoningEffortMismatch,
            ));
        }
        if input.model() != registration.logical_model() {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ModelMismatch,
            ));
        }
        let Some(entry) = self.inner.entries.lock().await.get(&binding).cloned() else {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ProcessBindingMissing,
            ));
        };
        if entry.poisoned.load(Ordering::Acquire) {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::ProcessPoisoned,
            ));
        }
        if entry.registration_identity != registration.identity() {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::RegistrationIdentityMismatch,
            ));
        }
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(bound_turn_rejected(
                crate::AiCodexBoundTurnRejection::TurnAlreadyActive,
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
                        Some(crate::AiCodexBoundTurnRejection::CursorFingerprintMismatch)
                    } else if bootstrap_fingerprint != &input_instruction_fingerprint {
                        Some(crate::AiCodexBoundTurnRejection::BootstrapFingerprintMismatch)
                    } else if *reasoning_effort != input.reasoning_effort() {
                        Some(crate::AiCodexBoundTurnRejection::ReasoningEffortMismatch)
                    } else if dynamic_tools != input.tools()
                        || web_search.as_ref() != input.web_search()
                    {
                        Some(crate::AiCodexBoundTurnRejection::FrozenDefinitionMismatch)
                    } else {
                        *activation = EmptyThreadActivation::Consumed;
                        None
                    }
                }
                EmptyThreadActivation::Vacant
                | EmptyThreadActivation::Creating
                | EmptyThreadActivation::Consumed => {
                    Some(crate::AiCodexBoundTurnRejection::ActivationUnavailable)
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
}
