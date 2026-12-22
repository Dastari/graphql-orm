//! Run-scoped process pool: admission, entries, interruption and close.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use super::super::{AiCodexAppServerVersionObservation, AiCodexAppServerVersionReadiness};
use super::launch_profile::AiCodexAppServerLaunchProfile;
use super::process::{
    AiCodexAppServerLaunchedProcess, AiCodexAppServerRunProcessFactory, provider_timeout_error,
};
use super::registration::AiCodexAppServerRegistration;
use super::run_limits::AiCodexAppServerRunLimits;
use super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, ModelReasoningEffort, ModelToolDefinition, ProviderError,
};

/// Bounded process pool retaining at most one app-server process per exact
/// claimed-run binding.
///
/// Processes are never shared across bindings. A run freezes its registration
/// identity on first use, rejects concurrent turns, and requires explicit
/// close at every coordinator terminal boundary. This pool contains no
/// durable resume cursor and never resumes a provider thread after restart.
#[derive(Clone)]
pub struct AiCodexAppServerRunPool {
    pub(super) inner: Arc<RunPoolInner>,
}

impl std::fmt::Debug for AiCodexAppServerRunPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerRunPool")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

pub(super) struct RunPoolInner {
    pub(super) factory: Arc<dyn AiCodexAppServerRunProcessFactory>,
    pub(super) limits: AiCodexAppServerRunLimits,
    pub(super) admission: Arc<Semaphore>,
    registration_identities: Mutex<BTreeMap<AiProviderRunBinding, String>>,
    pub(super) entries: Mutex<BTreeMap<AiProviderRunBinding, Arc<RunEntry>>>,
}

pub(super) struct RunEntry {
    pub(super) registration_identity: String,
    pub(super) process: Arc<AiCodexAppServerLaunchedProcess>,
    _admission: OwnedSemaphorePermit,
    pub(super) turn_count: AtomicU32,
    pub(super) turn_active: AtomicBool,
    poisoned: AtomicBool,
    /// Dynamic tool calls currently executing through the coordinator-owned
    /// responder for this exact run process.
    pub(super) dynamic_tool_calls_in_flight: AtomicU64,
    /// Closes the race between beginning interruption and checking the
    /// in-flight counter after the provider acknowledgement.
    pub(super) interrupt_started: AtomicBool,
    /// Remembers a tool call dispatched after interruption began. Once set it
    /// is never cleared: that ordering is outside the measured settlement
    /// evidence even if the responder finishes before the acknowledgement.
    pub(super) dynamic_tool_call_after_interrupt: AtomicBool,
    pub(super) empty_thread: Mutex<EmptyThreadActivation>,
}

impl RunEntry {
    pub(super) fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire) || self.process.kill_requested.load(Ordering::Acquire)
    }
}

pub(super) enum EmptyThreadActivation {
    Vacant,
    Creating,
    Available {
        cursor_fingerprint: String,
        bootstrap_fingerprint: String,
        reasoning_effort: ModelReasoningEffort,
        dynamic_tools: Vec<ModelToolDefinition>,
        web_search: Option<AiCodexAppServerWebSearchTurnConfig>,
    },
    Consumed,
}

pub(super) fn bound_turn_rejected(reason: crate::AiProviderBoundTurnRejection) -> ProviderError {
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

pub(super) fn retained_session_matches_effort(
    registration: &AiCodexAppServerRegistration,
    session: &crate::AiOpenedProviderSession,
    effort: ModelReasoningEffort,
) -> bool {
    registration.admits_provider_session_effort(
        session.claim().descriptor().registration_fingerprint(),
        effort,
    )
}

pub(super) struct ActiveTurnGuard {
    pub(super) entry: Arc<RunEntry>,
    pub(super) completed: bool,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.entry.poisoned.store(true, Ordering::Release);
            self.entry.process.force_kill();
        }
        self.entry.turn_active.store(false, Ordering::Release);
    }
}

impl AiCodexAppServerRunPool {
    /// Checks executable compatibility without credentials, business content or a model turn.
    /// Combine this advisory result with existing service readiness. Every model launch
    /// rechecks fresh image evidence; maintenance deletion bypasses only version admission.
    pub async fn check_version_readiness(
        &self,
        registration: &AiCodexAppServerRegistration,
    ) -> AiCodexAppServerVersionReadiness {
        if registration.supported_versions.is_none() {
            return AiCodexAppServerVersionReadiness::NotDeclared;
        }
        let observation = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.observe_version(registration),
        )
        .await
        .unwrap_or_else(|_| AiCodexAppServerVersionObservation::probe_failed());
        registration.version_readiness(&observation)
    }

    /// Creates a bounded exact-run process pool.
    pub fn new(
        factory: Arc<dyn AiCodexAppServerRunProcessFactory>,
        limits: AiCodexAppServerRunLimits,
    ) -> Self {
        Self {
            inner: Arc::new(RunPoolInner {
                factory,
                limits,
                admission: Arc::new(Semaphore::new(limits.maximum_processes)),
                registration_identities: Mutex::new(BTreeMap::new()),
                entries: Mutex::new(BTreeMap::new()),
            }),
        }
    }

    /// Whether the trusted process factory implements one exact closed launch
    /// profile.
    pub fn supports_launch_profile(&self, profile: AiCodexAppServerLaunchProfile) -> bool {
        self.inner.factory.supports_launch_profile(profile)
    }

    /// Explicit immutable owning-factory attestation for final protected text/image delivery.
    /// This alone grants no egress, budget, resource access or execution authority.
    pub fn supports_tool_result_source_delivery(&self) -> bool {
        self.inner.factory.supports_tool_result_source_delivery()
    }

    /// Entry of a turn that does not resume a stored thread.
    pub(super) async fn entry(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<Arc<RunEntry>, ProviderError> {
        self.admit(binding, registration, false)
            .await
            .map_err(Into::into)
    }

    pub(super) async fn admit(
        &self,
        binding: AiProviderRunBinding,
        registration: Arc<AiCodexAppServerRegistration>,
        resumes_stored_thread: bool,
    ) -> Result<Arc<RunEntry>, AdmissionRefusal> {
        if !self.supports_launch_profile(registration.launch_profile()) {
            return Err(ProviderError::Unsupported.into());
        }
        let mut identities = self.inner.registration_identities.lock().await;
        let identity_is_new = if let Some(identity) = identities.get(&binding) {
            if identity != registration.identity() {
                return Err(ProviderError::Rejected.into());
            }
            false
        } else {
            true
        };
        let mut entries = self.inner.entries.lock().await;
        let mut thread_unused = resumes_stored_thread;
        if entries
            .get(&binding)
            .is_some_and(|entry| entry.is_poisoned())
        {
            entries.remove(&binding);
            // That process belonged to this same run and may have used the
            // thread.
            thread_unused = false;
        }
        // Both capacity checks come before the launch, and a thread is only
        // resumed inside a launched process.
        let full = || AdmissionRefusal::at_capacity(thread_unused);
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
            return Err(full());
        }
        let admission = self
            .inner
            .admission
            .clone()
            .try_acquire_owned()
            .map_err(|_| full())?;
        let launched = tokio::time::timeout(
            self.inner.limits.startup_timeout,
            self.inner.factory.launch(registration.clone()),
        )
        .await;
        let process = match launched {
            Ok(Ok(process)) => process,
            _ if registration.supported_versions.is_some() => {
                // Launch is initialization only: no thread/model operation was invoked.
                return Err(ProviderError::LaunchRefused(
                    crate::AiProviderLaunchRefusal::ProbeFailed,
                )
                .into());
            }
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(ProviderError::Unavailable.into()),
        };
        let readiness = registration.version_readiness(&process.version_observation);
        if let Some(refusal) = readiness.launch_refusal() {
            // No thread or model operation has crossed transport. Drop kills the tree,
            // and the local admission guard releases capacity on this return.
            return Err(ProviderError::LaunchRefused(refusal).into());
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
