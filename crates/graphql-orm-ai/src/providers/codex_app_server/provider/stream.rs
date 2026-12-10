use std::sync::Arc;

use super::super::run_pool::retained_session_matches_effort;
use super::super::turn_input::{
    AiCodexAppServerDispatchTurn, AiCodexAppServerTurnInput, CodexReferenceDelivery,
};
use super::AiCodexAppServerProvider;
use super::adapter::validate_registration_web_search;
use crate::{
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

impl AiCodexAppServerProvider {
    pub(super) async fn stream_inner(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_unavailable_parts();
        let delivery = CodexReferenceDelivery::new(
            &request,
            &references,
            self.registration.resolved_entity_reference_delivery(),
        );
        self.capabilities_inner()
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
            return Err(ProviderError::Rejected);
        }
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_model_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_model_request(request)?
        }
        .with_tool_result_context(&context)?;
        let input = AiCodexAppServerDispatchTurn {
            input,
            delivery,
            process: None,
        };
        context.authorize_tool_source_delivery().await?;
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => {
                    self.pool
                        .start_bound_turn(binding, self.registration.clone(), session, input)
                        .await
                }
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
        }
    }

    pub(super) async fn stream_with_dynamic_tools_inner(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_unavailable_parts();
        let delivery = CodexReferenceDelivery::new(
            &request,
            &references,
            self.registration.resolved_entity_reference_delivery(),
        );
        if !self.registration.experimental_dynamic_tools()
            || !self
                .pool
                .supports_launch_profile(self.registration.launch_profile())
        {
            return Err(ProviderError::Unsupported);
        }
        self.capabilities_inner()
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
            return Err(ProviderError::Rejected);
        }

        if retained.as_ref().is_some_and(|session| {
            !retained_session_matches_effort(&self.registration, session, request.reasoning_effort)
        }) {
            return Err(ProviderError::Rejected);
        }
        let input = if retained.is_some() {
            AiCodexAppServerTurnInput::try_from_retained_dynamic_request(
                request,
                self.registration.bootstrap_instructions(),
            )?
        } else {
            AiCodexAppServerTurnInput::try_from_dynamic_request(request)?
        }
        .with_tool_result_context(&context)?;
        let input = AiCodexAppServerDispatchTurn {
            input,
            delivery,
            process: None,
        };
        context.authorize_tool_source_delivery().await?;
        if let Some(session) = retained {
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => {
                    self.pool
                        .start_bound_dynamic_turn(
                            binding,
                            self.registration.clone(),
                            session,
                            input,
                            responder,
                        )
                        .await
                }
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
        }
    }
}
