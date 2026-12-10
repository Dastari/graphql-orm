use std::sync::atomic::Ordering;

use async_trait::async_trait;
use futures::stream;

use crate::{
    AiProvider, ModelRequest, ProviderBackgroundBinding, ProviderBackgroundObservation,
    ProviderBackgroundRetrievalBinding, ProviderBackgroundRetrievalContext,
    ProviderBackgroundSubmission, ProviderCapabilities, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};

#[cfg(test)]
use super::types::MockBackgroundRetrievalFailure;
use super::types::MockProvider;

#[async_trait]
impl AiProvider for MockProvider {
    fn provider_kind(&self) -> ProviderKind {
        self.kind.clone()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities.clone()
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&self.kind, request)?;
        #[cfg(test)]
        if let Some(category) = self.prepare_failure {
            return Err(ProviderError::Classified(category));
        }
        Ok(())
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        context.validate_request(&self.kind, dispatch.request())?;
        self.capture_wire(&dispatch);
        #[cfg(test)]
        if let Some(category) = self.stream_failure {
            return Err(ProviderError::Classified(category));
        }
        #[cfg(test)]
        if let Some(session) = context.provider_session() {
            self.provider_session_activations
                .lock()
                .map_err(|_| ProviderError::Unavailable)?
                .push(session.activation());
        }
        self.request_count.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        let events = match &self.event_batches {
            Some(batches) => batches
                .lock()
                .map_err(|_| ProviderError::Unavailable)?
                .pop_front()
                .ok_or(ProviderError::Unavailable)?,
            None => self.events.clone(),
        };
        #[cfg(not(test))]
        let events = self.events.clone();
        #[cfg(test)]
        let stream_items = {
            let mut stream_items = events.iter().cloned().map(Ok).collect::<Vec<_>>();
            if self.stateless_native_item_rejected {
                stream_items.push(Err(ProviderError::StatelessNativeItemRejected));
            }
            stream_items
        };
        #[cfg(not(test))]
        let stream_items = events.iter().cloned().map(Ok).collect::<Vec<_>>();
        Ok(Box::pin(stream::iter(stream_items)))
    }

    async fn create_empty_session(
        &self,
        _binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if descriptor.provider_kind() != &self.kind || descriptor.provider_model() != request.model
        {
            return Err(ProviderError::Rejected);
        }
        #[cfg(test)]
        return self
            .provider_session_cursor
            .clone()
            .ok_or(ProviderError::Unsupported);
        #[cfg(not(test))]
        Err(ProviderError::Unsupported)
    }

    async fn discard_empty_session(
        &self,
        _binding: &crate::AiProviderRunBinding,
        descriptor: &crate::AiProviderSessionDescriptor,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if descriptor.provider_kind() != &self.kind || cursor.kind().is_empty() {
            return Err(ProviderError::Rejected);
        }
        #[cfg(test)]
        {
            if self.provider_session_cursor.as_ref() != Some(cursor) {
                return Err(ProviderError::Rejected);
            }
            self.discarded_provider_sessions
                .fetch_add(1, Ordering::AcqRel);
            return Ok(());
        }
        #[cfg(not(test))]
        Err(ProviderError::Unsupported)
    }

    async fn submit_background(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        context.validate_request(&self.kind, dispatch.request())?;
        self.capture_wire(&dispatch);
        #[cfg_attr(not(test), allow(unused_variables))]
        let (request, _) = dispatch.into_parts();
        if binding.submission_key().is_empty() || binding.provider_profile_id().is_empty() {
            return Err(ProviderError::Rejected);
        }
        #[cfg(test)]
        {
            if let Some(delay) = self.background_delay {
                tokio::time::sleep(delay).await;
            }
            let (response_id, status, created_at) = self
                .background_submission
                .clone()
                .ok_or(ProviderError::Unsupported)?;
            let maximum_output_tokens = request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?;
            let (provider_model, maximum_output_tokens, provider_store) = self
                .background_binding
                .clone()
                .unwrap_or((request.model, maximum_output_tokens, false));
            self.request_count.fetch_add(1, Ordering::AcqRel);
            Ok(ProviderBackgroundSubmission::new(
                response_id,
                status,
                created_at,
                provider_model,
                maximum_output_tokens,
                provider_store,
            ))
        }
        #[cfg(not(test))]
        {
            let _ = binding;
            Err(ProviderError::Unsupported)
        }
    }

    async fn retrieve_background(
        &self,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        if !context.permits(&self.kind, &binding) {
            return Err(ProviderError::EgressDenied);
        }
        #[cfg(test)]
        {
            self.request_count.fetch_add(1, Ordering::AcqRel);
            if let Some(failure) = self.background_retrieval_failure {
                return Err(match failure {
                    MockBackgroundRetrievalFailure::RateLimited => ProviderError::RateLimited,
                    MockBackgroundRetrievalFailure::Unavailable => ProviderError::Unavailable,
                    MockBackgroundRetrievalFailure::CredentialUnavailable => {
                        ProviderError::CredentialUnavailable
                    }
                    MockBackgroundRetrievalFailure::Rejected => ProviderError::Rejected,
                });
            }
            let observation = self
                .background_observation
                .clone()
                .ok_or(ProviderError::Unsupported)?;
            Ok(observation)
        }
        #[cfg(not(test))]
        {
            let _ = binding;
            Err(ProviderError::Unsupported)
        }
    }
}
