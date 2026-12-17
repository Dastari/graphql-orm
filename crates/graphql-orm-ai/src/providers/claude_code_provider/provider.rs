//! Process-slot pool, launch admission, context validation, and turn guards.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use tokio::sync::Mutex;

use super::process::{AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory};
use super::registration::AiClaudeCodeRegistration;
use super::version_readiness::AiClaudeCodeVersionReadiness;
use crate::{
    AiProviderRunBinding, ModelRequest, ProviderError, ProviderKind, ProviderRequestContext,
};

pub(super) fn rejected() -> ProviderError {
    ProviderError::Rejected
}

pub(super) fn timeout() -> ProviderError {
    ProviderError::Classified(crate::AiProviderFailureCategory::Timeout)
}

pub(super) struct Entry {
    _slot: tokio::sync::OwnedSemaphorePermit,
    pub(super) process: Arc<AiClaudeCodeLaunchedProcess>,
    pub(super) active: AtomicBool,
}

pub(super) struct TurnGuard {
    pub(super) entry: Arc<Entry>,
    pub(super) complete: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.entry.active.store(false, Ordering::Release);
        if !self.complete {
            self.entry.process.terminate();
        }
    }
}

pub(super) struct PendingLaunch {
    cancelled: AtomicBool,
    wake: tokio::sync::Notify,
}

struct PendingGuard<'a> {
    pending: &'a SyncMutex<BTreeMap<AiProviderRunBinding, Arc<PendingLaunch>>>,
    binding: AiProviderRunBinding,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&self.binding);
        }
    }
}

/// Run-scoped Claude Code local harness provider (`--no-session-persistence`,
/// `BrokerOnly`).
///
/// Registered profile-bound under [`ProviderKind::LocalHarness`] so it can
/// coexist beside Codex app-server and Grok ACP adapters in one
/// [`crate::AiRuntime`]. No process is admitted until its factory proves the
/// exact closed registration (and fresh version evidence when
/// [`super::AiClaudeCodeSupportedVersions`] is declared).
pub struct AiClaudeCodeProvider {
    pub(super) registration: Arc<AiClaudeCodeRegistration>,
    pub(super) factory: Arc<dyn AiClaudeCodeProcessFactory>,
    pub(super) entries: Mutex<BTreeMap<AiProviderRunBinding, Arc<Entry>>>,
    launches: Mutex<()>,
    pub(super) pending: SyncMutex<BTreeMap<AiProviderRunBinding, Arc<PendingLaunch>>>,
    maximum_processes: usize,
    pub(super) slots: Arc<tokio::sync::Semaphore>,
    pub(super) turn_timeout: Duration,
    pub(super) startup_timeout: Duration,
    pub(super) interrupt_timeout: Duration,
}

impl AiClaudeCodeProvider {
    /// Constructs a bounded run-scoped provider; a non-admitting factory
    /// remains disabled.
    ///
    /// # Errors
    ///
    /// Rejects zero or over-64 process capacity, or zero or over-one-hour turn
    /// timeouts.
    pub fn new(
        registration: Arc<AiClaudeCodeRegistration>,
        factory: Arc<dyn AiClaudeCodeProcessFactory>,
        maximum_processes: usize,
        turn_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        if !(1..=64).contains(&maximum_processes)
            || turn_timeout.is_zero()
            || turn_timeout > Duration::from_secs(3600)
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(Self {
            registration,
            factory,
            entries: Mutex::new(BTreeMap::new()),
            launches: Mutex::new(()),
            pending: SyncMutex::new(BTreeMap::new()),
            maximum_processes,
            slots: Arc::new(tokio::sync::Semaphore::new(maximum_processes)),
            turn_timeout,
            startup_timeout: Duration::from_secs(30),
            interrupt_timeout: Duration::from_secs(5),
        })
    }

    /// Evaluates current executable version readiness against the factory's
    /// fresh observation and the registration's optional exact allow-list.
    pub fn version_readiness(&self) -> AiClaudeCodeVersionReadiness {
        self.factory.version_observation(&self.registration).check(
            self.registration.supported_versions(),
            self.registration.executable_sha256(),
            self.registration.executable_version(),
        )
    }

    /// Whether exact-version launcher and protocol acceptance is proven.
    pub fn is_admitted(&self) -> bool {
        self.factory.admits(&self.registration) && self.version_readiness().is_ready()
    }

    /// Frozen immutable registration owned by this provider.
    pub fn registration(&self) -> &AiClaudeCodeRegistration {
        &self.registration
    }

    pub(super) async fn entry(
        &self,
        binding: AiProviderRunBinding,
    ) -> Result<Arc<Entry>, ProviderError> {
        if let Some(refusal) = self.version_readiness().launch_refusal() {
            return Err(ProviderError::LaunchRefused(refusal));
        }
        if !self.factory.admits(&self.registration) {
            return Err(ProviderError::Unsupported);
        }
        {
            let entries = self.entries.lock().await;
            if let Some(entry) = entries.get(&binding) {
                if entry.process.is_killed() {
                    return Err(rejected());
                }
                return Ok(entry.clone());
            }
        }
        let pending = Arc::new(PendingLaunch {
            cancelled: AtomicBool::new(false),
            wake: tokio::sync::Notify::new(),
        });
        {
            let mut all = self.pending.lock().map_err(|_| rejected())?;
            if all.contains_key(&binding) {
                return Err(rejected());
            }
            all.insert(binding, pending.clone());
        }
        let _pending_guard = PendingGuard {
            pending: &self.pending,
            binding,
        };
        let _launch = tokio::time::timeout(self.startup_timeout, self.launches.lock())
            .await
            .map_err(|_| timeout())?;
        let entries = self.entries.lock().await;
        if let Some(entry) = entries.get(&binding) {
            if entry.process.is_killed() {
                return Err(rejected());
            }
            return Ok(entry.clone());
        }
        if entries.len() >= self.maximum_processes
            || entries
                .keys()
                .filter(|b| b.owner_fingerprint() == binding.owner_fingerprint())
                .count()
                >= 1
        {
            return Err(ProviderError::RateLimited);
        }
        drop(entries);
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderError::RateLimited)?;
        if pending.cancelled.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }
        let process = tokio::select! {
            () = pending.wake.notified() => return Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                self.factory.launch(self.registration.clone()),
            ) => result.map_err(|_| timeout())??,
        };
        let entry = Arc::new(Entry {
            _slot: slot,
            process: Arc::new(process),
            active: AtomicBool::new(false),
        });
        let mut entries = self.entries.lock().await;
        if pending.cancelled.load(Ordering::Acquire) {
            entry.process.terminate();
            return Err(ProviderError::Cancelled);
        }
        entries.insert(binding, entry.clone());
        Ok(entry)
    }

    pub(super) fn cancel_pending(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<bool, ProviderError> {
        let pending = self.pending.lock().map_err(|_| rejected())?;
        if let Some(launch) = pending.get(binding) {
            launch.cancelled.store(true, Ordering::Release);
            launch.wake.notify_one();
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub(super) fn validate_context(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<AiProviderRunBinding, ProviderError> {
        if let Some(refusal) = self.version_readiness().launch_refusal() {
            return Err(ProviderError::LaunchRefused(refusal));
        }
        if !self.factory.admits(&self.registration) {
            return Err(ProviderError::Unsupported);
        }
        // Slice A is run-scoped (--no-session-persistence): refuse retained
        // provider sessions cleanly before dispatch.
        if context.provider_session().is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.registration.validate_request(request)?;
        context.validate_request(&ProviderKind::LocalHarness, request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            request,
            self.registration.provider_profile_id(),
        )?;
        context.run_binding().ok_or_else(rejected)
    }

    pub(super) async fn activate(
        &self,
        binding: AiProviderRunBinding,
    ) -> Result<TurnGuard, ProviderError> {
        let entry = self.entry(binding).await?;
        if entry.active.swap(true, Ordering::AcqRel) {
            return Err(rejected());
        }
        let guard = TurnGuard {
            entry: entry.clone(),
            complete: false,
        };
        let init = tokio::time::timeout(self.startup_timeout, entry.process.process().initialize())
            .await
            .map_err(|_| timeout())
            .and_then(|result| result);
        if let Err(error) = init {
            entry.process.terminate();
            entry.active.store(false, Ordering::Release);
            // Drop the dead entry so a cancelled/failed pre-dispatch init
            // does not occupy the binding slot.
            self.entries.lock().await.remove(&binding);
            return Err(error);
        }
        Ok(guard)
    }
}
