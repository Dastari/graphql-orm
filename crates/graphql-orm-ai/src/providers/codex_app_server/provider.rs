//! `AiProvider` adapter and retained-session deletion service.

use std::sync::Arc;

use agql_auth::Clock;
use async_trait::async_trait;

use super::constants::MAXIMUM_FRAME_BYTES;
use super::registration::AiCodexAppServerRegistration;
use super::run_pool::{AiCodexAppServerRunPool, retained_session_matches_effort};
use super::turn_input::{AiCodexAppServerTurnDispatch, AiCodexAppServerTurnInput};
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiProvider, AiProviderDispatchOutcome, AiProviderRunBinding, AiProviderRunCloseOutcome,
    AiProviderRunCloseReason, AiProviderRunInterruptOutcome, ModelBuiltinTool, ModelRequest,
    ProviderCapabilities, ProviderDynamicToolResponder, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};

pub(super) fn codex_dispatch_outcome(
    result: Result<ProviderEventStream, AdmissionRefusal>,
) -> AiProviderDispatchOutcome {
    match result {
        Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
        Err(refusal @ AdmissionRefusal::SessionUnused(_)) => {
            AiProviderDispatchOutcome::RejectedBeforeDispatch(refusal.into())
        }
        Err(AdmissionRefusal::Other(
            error @ (ProviderError::LaunchRefused(_)
            | ProviderError::NewlyBoundTurnRejected(_)
            | ProviderError::RetainedTurnRejected(_)),
        )) => AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        Err(AdmissionRefusal::Other(error)) => {
            AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error)
        }
    }
}

/// Strict Codex app-server provider adapter.
///
/// The default registration is tool-free and starts fresh ephemeral threads.
/// An exact provider-session turn may instead resume a protected cursor, and
/// an explicit experimental registration may offer reviewed dynamic tools
/// whose execution remains coordinator-owned. Native web search is a separate
/// default-off built-in. Other provider built-ins, stateless conversation
/// continuations, attachments, structured output, and raw reasoning remain
/// unavailable.
#[derive(Clone, Debug)]
pub struct AiCodexAppServerProvider {
    registration: Arc<AiCodexAppServerRegistration>,
    pub(super) pool: AiCodexAppServerRunPool,
}

impl AiCodexAppServerProvider {
    /// Creates a provider bound to one immutable registration and process
    /// pool.
    pub fn new(
        registration: Arc<AiCodexAppServerRegistration>,
        pool: AiCodexAppServerRunPool,
    ) -> Self {
        Self { registration, pool }
    }

    /// Exact immutable deployment registration.
    pub fn registration(&self) -> &AiCodexAppServerRegistration {
        &self.registration
    }

    /// Creates the exact retained-thread cleanup adapter using the host's
    /// trusted clock.
    pub fn provider_session_deletion_service(
        &self,
        clock: Arc<dyn Clock>,
    ) -> AiCodexAppServerProviderSessionDeletionService {
        AiCodexAppServerProviderSessionDeletionService {
            registration: self.registration.clone(),
            pool: self.pool.clone(),
            clock,
        }
    }
}

fn validate_registration_web_search(
    registration: &AiCodexAppServerRegistration,
    request: &ModelRequest,
) -> Result<(), ProviderError> {
    let requested = request
        .builtin_tools
        .iter()
        .any(|tool| matches!(tool, ModelBuiltinTool::WebSearch { .. }));
    if requested && !registration.launch_profile().web_search_enabled() {
        return Err(ProviderError::Unsupported);
    }
    Ok(())
}

/// Bounded deletion/absence adapter for retained Codex app-server threads.
#[derive(Clone)]
pub struct AiCodexAppServerProviderSessionDeletionService {
    registration: Arc<AiCodexAppServerRegistration>,
    pool: AiCodexAppServerRunPool,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for AiCodexAppServerProviderSessionDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerProviderSessionDeletionService")
            .field("registration", &self.registration.identity())
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl crate::AiProviderSessionDeletionService for AiCodexAppServerProviderSessionDeletionService {
    async fn delete_or_confirm_absent(
        &self,
        request: &crate::AiProviderSessionDeletionRequest,
    ) -> Result<crate::AiProviderSessionAbsenceProof, ProviderError> {
        let descriptor = request.claim().descriptor();
        if !self.registration.owns_cleanup_namespace(descriptor)
            || request.cursor().kind() != "codex.app_server.thread.v2"
        {
            return Err(ProviderError::Rejected);
        }
        self.pool
            .delete_or_confirm_detached_thread_absent(self.registration.clone(), request.cursor())
            .await?;
        Ok(crate::AiProviderSessionAbsenceProof::for_request(
            request,
            self.clock.now(),
        ))
    }
}

impl AiCodexAppServerProvider {
    async fn start_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, AdmissionRefusal> {
        let (request, references) = dispatch.into_unavailable_parts();
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        context.validate_request(&ProviderKind::LocalHarness, &request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            &request,
            self.registration.provider_profile_id(),
        )?;
        validate_registration_web_search(&self.registration, &request)?;
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        let retained = context.provider_session().cloned();
        if retained.as_ref().is_some_and(|session| {
            !retained_session_matches_effort(&self.registration, session, request.reasoning_effort)
        }) {
            return Err(ProviderError::Rejected.into());
        }
        let resolved =
            AiCodexAppServerTurnDispatch::resolve_input(&self.registration, &request, references);
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_model_request(request)?
        }
        .with_tool_result_context(&context)?;
        context.authorize_tool_source_delivery().await?;
        let input = AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope: None,
        };
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => self
                    .pool
                    .start_bound_turn(binding, self.registration.clone(), session, input)
                    .await
                    .map_err(Into::into),
                crate::AiProviderSessionActivation::ExistingRetained => {
                    self.pool
                        .start_retained_turn(binding, self.registration.clone(), session, input)
                        .await
                }
            }
        } else {
            self.pool
                .start_fresh_turn(binding, self.registration.clone(), input)
                .await
                .map_err(Into::into)
        }
    }

    async fn start_dynamic_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, AdmissionRefusal> {
        let (request, references) = dispatch.into_unavailable_parts();
        if !self.registration.experimental_dynamic_tools()
            || !self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
        {
            return Err(ProviderError::Unsupported.into());
        }
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        context.validate_request(&ProviderKind::LocalHarness, &request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            &request,
            self.registration.provider_profile_id(),
        )?;
        validate_registration_web_search(&self.registration, &request)?;
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        let retained = context.provider_session().cloned();
        if request.native_approved_outcome_hash().is_some()
            && retained.as_ref().is_none_or(|session| {
                session.activation() != crate::AiProviderSessionActivation::ExistingRetained
            })
        {
            return Err(ProviderError::Rejected.into());
        }

        if retained.as_ref().is_some_and(|session| {
            !retained_session_matches_effort(&self.registration, session, request.reasoning_effort)
        }) {
            return Err(ProviderError::Rejected.into());
        }
        let resolved =
            AiCodexAppServerTurnDispatch::resolve_input(&self.registration, &request, references);
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_dynamic_request(request)?
        }
        .with_tool_result_context(&context)?;
        context.authorize_tool_source_delivery().await?;
        let input = AiCodexAppServerTurnDispatch {
            input,
            resolved,
            scope: None,
        };
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => self
                    .pool
                    .start_bound_dynamic_turn(
                        binding,
                        self.registration.clone(),
                        session,
                        input,
                        responder,
                    )
                    .await
                    .map_err(Into::into),
                crate::AiProviderSessionActivation::ExistingRetained => {
                    self.pool
                        .start_retained_dynamic_turn(
                            binding,
                            self.registration.clone(),
                            session,
                            input,
                            responder,
                        )
                        .await
                }
            }
        } else {
            self.pool
                .start_dynamic_turn(binding, self.registration.clone(), input, responder)
                .await
                .map_err(Into::into)
        }
    }
}

#[async_trait]
impl AiProvider for AiCodexAppServerProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_registered_profile(
            ProviderKind::LocalHarness,
            self.registration.provider_profile_id(),
        )
    }

    // Dynamic tools are installed once by `thread/start`; bound `turn/start` requests carry
    // none and are rejected with `FrozenDefinitionMismatch` unless they equal that set.
    fn freezes_session_tool_surface(&self) -> bool {
        self.registration.experimental_dynamic_tools()
    }

    fn supports_tool_result_images(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    fn supports_tool_result_source_delivery(&self) -> bool {
        self.registration.experimental_dynamic_tools()
            && self.registration.guarded_tool_result_source_delivery
            && self.pool.supports_tool_result_source_delivery()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
    }

    fn supports_tool_result_image_policy(&self, descriptor: &crate::AiToolDescriptor) -> bool {
        let Some(policy) = &descriptor.result_media else {
            return true;
        };
        let wire = policy
            .limits()
            .maximum_raw_bytes()
            .div_ceil(3)
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(descriptor.maximum_result_bytes))
            .and_then(|bytes| {
                bytes.checked_add(u64::from(policy.limits().maximum_images()) * 1024 + 1024)
            });
        self.supports_tool_result_images()
            && wire.is_some_and(|bytes| bytes <= MAXIMUM_FRAME_BYTES as u64)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        let dynamic_tools_available = self.registration.experimental_dynamic_tools()
            && self
                .pool
                .supports_launch_profile(self.registration.launch_profile());
        ProviderCapabilities {
            capability_delivery_modes: if dynamic_tools_available {
                [
                    crate::AiCapabilityDeliveryMode::ProviderDeferred,
                    crate::AiCapabilityDeliveryMode::FixedBroker,
                ]
                .into_iter()
                .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: dynamic_tools_available,
            web_search: self.registration.launch_profile().web_search_enabled()
                && self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile()),
            provider_retained_continuation: true,
            image_input: self.supports_tool_result_images(),
            local: true,
            reasoning_effort_profiles: self
                .registration
                .reasoning_effort_profile()
                .cloned()
                .into_iter()
                .collect(),
            ..ProviderCapabilities::default()
        }
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.start_turn(dispatch, context).await.map_err(Into::into)
    }

    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        codex_dispatch_outcome(self.start_turn(request, context).await)
    }

    async fn stream_with_dynamic_tools(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.start_dynamic_turn(dispatch, context, responder)
            .await
            .map_err(Into::into)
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
        codex_dispatch_outcome(self.start_dynamic_turn(request, context, responder).await)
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
        self.capabilities()
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        validate_registration_web_search(&self.registration, request)?;
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self.registration.admits_provider_session_effort(
                descriptor.registration_fingerprint(),
                request.reasoning_effort,
            )
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        let input = if request.tools.is_empty() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        } else {
            if !self.registration.experimental_dynamic_tools()
                || !self
                    .pool
                    .supports_launch_profile(self.registration.launch_profile())
            {
                return Err(ProviderError::Unsupported);
            }
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request.clone(),
                self.registration.bootstrap_instructions(),
            )?
        };
        self.pool
            .create_empty_thread(
                *binding,
                self.registration.clone(),
                input.reasoning_effort(),
                input.tools().to_vec(),
                input.web_search().cloned(),
            )
            .await
    }

    async fn discard_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if descriptor.provider_kind() != &ProviderKind::LocalHarness
            || descriptor.provider_profile_id() != self.registration.provider_profile_id()
            || descriptor.provider_model() != self.registration.logical_model()
            || !self
                .registration
                .admits_provider_session_fingerprint(descriptor.registration_fingerprint())
            || descriptor.protocol_version() != self.registration.protocol_version()
        {
            return Err(ProviderError::Rejected);
        }
        self.pool.discard_empty_thread(*binding, cursor).await
    }
}
