use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tokio::sync::Mutex;

use super::super::super::AiCodexAppServerVersionReadiness;
use super::super::constants::provider_timeout_error;
use super::super::registration::AiCodexAppServerRegistration;
use super::pool::{AiCodexAppServerRunPool, EmptyThreadActivation, RunEntry};
use crate::{
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, ProviderError,
};

impl AiCodexAppServerRunPool {
    pub(in super::super) async fn entry(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<Arc<RunEntry>, ProviderError> {
        if !self.supports_launch_profile(registration.launch_profile()) {
            return Err(ProviderError::Unsupported);
        }
        let mut identities = self.inner.registration_identities.lock().await;
        let identity_is_new = if let Some(identity) = identities.get(&binding) {
            if identity != registration.identity() {
                return Err(ProviderError::Rejected);
            }
            false
        } else {
            true
        };
        let mut entries = self.inner.entries.lock().await;
        if entries
            .get(&binding)
            .is_some_and(|entry| entry.poisoned.load(Ordering::Acquire))
        {
            entries.remove(&binding);
        }
        if let Some(entry) = entries.get(&binding) {
            debug_assert_eq!(entry.registration_identity, registration.identity());
            return Ok(entry.clone());
        }
        let owner_fingerprint = binding.owner_fingerprint();
        if entries
            .keys()
            .filter(|candidate| candidate.owner_fingerprint() == owner_fingerprint)
            .count()
            >= self.inner.limits.maximum_processes_per_owner
        {
            return Err(ProviderError::RateLimited);
        }
        let admission = self
            .inner
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        let launched = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration.clone()),
        )
        .await;
        let process = match launched {
            Ok(Ok(process)) => process,
            _ if registration.supported_versions.is_some() => {
                // Launch is initialization only: no thread/model operation was invoked.
                return Err(ProviderError::CodexVersionRefused(
                    AiCodexAppServerVersionReadiness::ProbeFailed,
                ));
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Err(ProviderError::Unavailable),
        };
        let readiness = registration.version_readiness(&process.version_observation);
        if !readiness.is_ready() {
            // No thread or model operation has crossed transport. Drop kills the tree,
            // and the local admission guard releases capacity on this return.
            return Err(ProviderError::CodexVersionRefused(readiness));
        }
        let entry = Arc::new(RunEntry {
            registration_identity: registration.identity().to_owned(),
            process: Arc::new(process),
            _admission: admission,
            turn_count: AtomicU32::new(0),
            turn_active: AtomicBool::new(false),
            poisoned: AtomicBool::new(false),
            dynamic_tool_calls_in_flight: AtomicU64::new(0),
            interrupt_started: AtomicBool::new(false),
            dynamic_tool_call_after_interrupt: AtomicBool::new(false),
            empty_thread: Mutex::new(EmptyThreadActivation::Vacant),
        });
        if identity_is_new {
            identities.insert(binding, registration.identity().to_owned());
        }
        entries.insert(binding, entry.clone());
        Ok(entry)
    }

    async fn remove(&self, binding: &AiProviderRunBinding) -> Option<Arc<RunEntry>> {
        self.inner.entries.lock().await.remove(binding)
    }

    pub(super) async fn invalidate(
        &self,
        binding: AiProviderRunBinding,
        expected: &Arc<RunEntry>,
        reason: AiProviderRunCloseReason,
    ) {
        let removed = {
            let mut entries = self.inner.entries.lock().await;
            if entries
                .get(&binding)
                .is_some_and(|entry| Arc::ptr_eq(entry, expected))
            {
                entries.remove(&binding)
            } else {
                None
            }
        };
        if let Some(entry) = removed {
            let _ = tokio::time::timeout(
                self.inner.limits.shutdown_timeout,
                entry.process.shutdown(reason),
            )
            .await;
        }
    }

    /// Interrupts the active turn for one exact fenced binding.
    ///
    /// This method contains no cancellation authority. Callers must first
    /// observe authoritative durable cancellation or lease loss.
    ///
    /// # Settlement provenance
    ///
    /// A confirmed interrupt of a turn with no unresolved dynamic tool call
    /// reports [`AiProviderRunInterruptOutcome::RequestedSettled`]. That is
    /// **version-observed behaviour, not a protocol promise**:
    /// `TurnInterruptResponse` is an empty object and nothing in the app-server
    /// contract guarantees discard. It rests on a measurement against
    /// `codex-cli 0.148.0` with `gpt-5.4`, interrupting mid-assistant-stream,
    /// which found that the interrupted partial turn is absent from
    /// `turn/completed` (`status=interrupted`, `items=0`), from
    /// `thread/turns/list` (the interrupted turn holds only its `userMessage`),
    /// from the on-disk rollout JSONL a later resume reloads, and from the
    /// model's context when the resumed thread is asked to quote its last line.
    /// The interrupted user message *is* retained, so a settled interrupt
    /// leaves a prompt with no reply — consistent with a durable transcript
    /// that recorded the same prompt and no answer.
    ///
    /// **Re-verify this on a Codex upgrade.** Behaviour with a dynamic tool
    /// call in flight was never measured, so an unresolved call or one first
    /// dispatched after interruption begins keeps the fail-closed
    /// [`AiProviderRunInterruptOutcome::Requested`]. A call that completed
    /// before interruption is not unresolved; the coordinator's separate
    /// durable-output guard still decides whether that turn may retain its
    /// binding.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when bounded interruption cannot
    /// be requested or confirmed.
    pub async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        let entry = self.inner.entries.lock().await.get(binding).cloned();
        let Some(entry) = entry else {
            return Ok(AiProviderRunInterruptOutcome::NotActive);
        };
        if !entry.turn_active.load(Ordering::Acquire) {
            return Ok(AiProviderRunInterruptOutcome::NotActive);
        }
        entry.interrupt_started.store(true, Ordering::SeqCst);
        tokio::time::timeout(
            self.inner.limits.interrupt_timeout,
            entry.process.interrupt(),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        if entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst) == 0
            && !entry
                .dynamic_tool_call_after_interrupt
                .load(Ordering::SeqCst)
        {
            return Ok(AiProviderRunInterruptOutcome::RequestedSettled);
        }
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    /// Removes and shuts down one exact run-scoped process.
    ///
    /// The reason is diagnostic lifecycle metadata and cannot alter durable
    /// run state. The process implementation's synchronous drop-kill remains
    /// the final cleanup fallback.
    ///
    /// # Errors
    ///
    /// Returns a non-sensitive provider error when bounded shutdown cannot be
    /// confirmed.
    pub async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        self.inner
            .registration_identities
            .lock()
            .await
            .remove(binding);
        let Some(entry) = self.remove(binding).await else {
            return Ok(AiProviderRunCloseOutcome::NotActive);
        };
        tokio::time::timeout(
            self.inner.limits.shutdown_timeout,
            entry.process.shutdown(reason),
        )
        .await
        .map_err(|_| provider_timeout_error())??;
        Ok(AiProviderRunCloseOutcome::Closed)
    }
}
