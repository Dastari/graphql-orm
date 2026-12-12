//! Pool operations that create, discard and delete retained threads.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::process::provider_timeout_error;
use super::registration::AiCodexAppServerRegistration;
use super::run_pool::{AiCodexAppServerRunPool, EmptyThreadActivation};
use super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use crate::{
    AiProviderFailureCategory, AiProviderRunBinding, AiProviderRunCloseReason,
    ModelReasoningEffort, ModelToolDefinition, ProviderError,
};

impl AiCodexAppServerRunPool {
    pub(super) async fn create_empty_thread(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        reasoning_effort: ModelReasoningEffort,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    ) -> Result<crate::AiProviderSessionCursor, ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile())
            || (!dynamic_tools.is_empty() && !registration.experimental_dynamic_tools())
            || (web_search.is_some() && !registration.launch_profile().web_search_enabled())
        {
            return Err(ProviderError::Unsupported);
        }
        registration
            .reasoning_effort_capabilities()
            .validate_reasoning_effort(registration.logical_model(), reasoning_effort)?;
        for tool in &dynamic_tools {
            tool.validate()?;
        }
        let entry = self.entry(binding, registration.clone()).await?;
        if entry.turn_count.load(Ordering::Acquire) != 0 {
            return Err(ProviderError::Rejected);
        }
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        {
            let mut activation = entry.empty_thread.lock().await;
            if !matches!(*activation, EmptyThreadActivation::Vacant) {
                entry.turn_active.store(false, Ordering::Release);
                return Err(ProviderError::Rejected);
            }
            *activation = EmptyThreadActivation::Creating;
        }
        let outcome = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            entry.process.create_empty_thread(
                registration.logical_model(),
                reasoning_effort,
                registration.bootstrap_instructions(),
                dynamic_tools.clone(),
                web_search.clone(),
            ),
        )
        .await;
        entry.turn_active.store(false, Ordering::Release);
        match outcome {
            Ok(Ok(cursor)) if cursor.kind() == "codex.app_server.thread.v2" => {
                *entry.empty_thread.lock().await = EmptyThreadActivation::Available {
                    cursor_fingerprint: cursor.fingerprint(),
                    bootstrap_fingerprint: registration
                        .bootstrap_instructions()
                        .fingerprint()
                        .to_owned(),
                    reasoning_effort,
                    dynamic_tools,
                    web_search,
                };
                Ok(cursor)
            }
            Ok(Ok(_)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(ProviderError::Classified(
                    AiProviderFailureCategory::ProtocolViolation,
                ))
            }
            Ok(Err(error)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(error)
            }
            Err(_) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(provider_timeout_error())
            }
        }
    }

    pub(super) async fn discard_empty_thread(
        &self,
        binding: AiProviderRunBinding,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        let entry = self
            .inner
            .entries
            .lock()
            .await
            .get(&binding)
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        if entry
            .turn_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ProviderError::Rejected);
        }
        let cursor_matches = {
            let activation = entry.empty_thread.lock().await;
            matches!(
                &*activation,
                EmptyThreadActivation::Available {
                    cursor_fingerprint,
                    ..
                } if cursor_fingerprint == &cursor.fingerprint()
            )
        };
        if !cursor_matches {
            entry.turn_active.store(false, Ordering::Release);
            self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                .await;
            return Err(ProviderError::Rejected);
        }
        let result = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            entry.process.delete_thread(cursor),
        )
        .await;
        entry.turn_active.store(false, Ordering::Release);
        match result {
            Ok(Ok(())) => {
                *entry.empty_thread.lock().await = EmptyThreadActivation::Consumed;
                Ok(())
            }
            Ok(Err(error)) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(error)
            }
            Err(_) => {
                self.invalidate(binding, &entry, AiProviderRunCloseReason::ProtocolViolation)
                    .await;
                Err(provider_timeout_error())
            }
        }
    }

    pub(super) async fn delete_or_confirm_detached_thread_absent(
        &self,
        registration: Arc<AiCodexAppServerRegistration>,
        cursor: &crate::AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile()) {
            return Err(ProviderError::Unsupported);
        }
        let permit = self
            .inner
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        let process = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration.clone()),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        // A delete acknowledgement or error code alone is not the cleanup
        // proof. Always confirm through a fresh content-discarding index scan.
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.delete_thread(cursor),
        )
        .await;
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.shutdown(AiProviderRunCloseReason::Completed),
        )
        .await;
        drop(process);
        let process = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        let confirmation = match tokio::time::timeout(
            self.inner.limits.startup_timeout,
            process.confirm_thread_absent(cursor),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(provider_timeout_error()),
        };
        let _ = tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            process.shutdown(AiProviderRunCloseReason::Completed),
        )
        .await;
        drop(process);
        drop(permit);
        confirmation
    }
}
