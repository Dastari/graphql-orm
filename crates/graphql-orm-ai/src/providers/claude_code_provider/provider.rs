//! Process-slot pool, linearized launch admission/cancellation, context
//! validation, and turn guards.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use tokio::sync::Notify;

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
    interrupted: AtomicBool,
    interrupt_wake: Notify,
}

impl Entry {
    pub(super) fn mark_interrupted(&self) {
        self.interrupted.store(true, Ordering::Release);
        self.interrupt_wake.notify_waiters();
    }

    pub(super) fn is_terminated(&self) -> bool {
        self.interrupted.load(Ordering::Acquire) || self.process.is_killed()
    }

    pub(super) fn interrupt_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.interrupt_wake.notified()
    }
}

pub(super) struct PendingLaunch {
    pub(super) cancelled: AtomicBool,
    pub(super) wake: Notify,
}

pub(super) enum BindingSlot {
    Launching(Arc<PendingLaunch>),
    Installed(Arc<Entry>),
}

pub(super) type BindingTable = BTreeMap<AiProviderRunBinding, BindingSlot>;

pub(super) fn remove_exact_entry(
    table: &SyncMutex<BindingTable>,
    binding: &AiProviderRunBinding,
    entry: &Arc<Entry>,
) {
    if let Ok(mut map) = table.lock()
        && let Some(BindingSlot::Installed(existing)) = map.get(binding)
        && Arc::ptr_eq(existing, entry)
    {
        map.remove(binding);
    }
}

pub(super) struct TurnGuard {
    pub(super) table: Arc<SyncMutex<BindingTable>>,
    pub(super) binding: AiProviderRunBinding,
    pub(super) entry: Arc<Entry>,
    pub(super) complete: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.entry.active.store(false, Ordering::Release);
        if !self.complete {
            self.entry.mark_interrupted();
            self.entry.process.terminate();
            // Synchronously reap the exact killed entry so dropping an active
            // guard, initialize future, or unpolled stream future immediately
            // releases its semaphore permit and binding capacity.
            remove_exact_entry(&self.table, &self.binding, &self.entry);
        }
    }
}

struct LaunchSlotGuard {
    table: Arc<SyncMutex<BindingTable>>,
    binding: AiProviderRunBinding,
    pending: Arc<PendingLaunch>,
    slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Drop for LaunchSlotGuard {
    fn drop(&mut self) {
        // Only reap if still armed (not transitioned into `Installed`).
        if self.slot.is_some() {
            if let Ok(mut map) = self.table.lock()
                && let Some(BindingSlot::Launching(existing)) = map.get(&self.binding)
                && Arc::ptr_eq(existing, &self.pending)
            {
                map.remove(&self.binding);
            }
            drop(self.slot.take());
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
    pub(super) table: Arc<SyncMutex<BindingTable>>,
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
            table: Arc::new(SyncMutex::new(BTreeMap::new())),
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

    #[cfg(test)]
    pub(super) fn binding_count(&self) -> usize {
        self.table.lock().map(|map| map.len()).unwrap_or(0)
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

        // Single linearized admission check + pending reservation under `table`.
        let (pending, mut launch_guard) = {
            let mut map = self.table.lock().map_err(|_| rejected())?;
            if let Some(slot) = map.get(&binding) {
                return match slot {
                    BindingSlot::Installed(entry) => {
                        if entry.is_terminated() {
                            map.remove(&binding);
                            Err(rejected())
                        } else {
                            Ok(entry.clone())
                        }
                    }
                    BindingSlot::Launching(_) => Err(rejected()),
                };
            }
            if map.len() >= self.maximum_processes
                || map
                    .keys()
                    .any(|b| b.owner_fingerprint() == binding.owner_fingerprint())
            {
                return Err(ProviderError::RateLimited);
            }
            let permit = self
                .slots
                .clone()
                .try_acquire_owned()
                .map_err(|_| ProviderError::RateLimited)?;
            let pending = Arc::new(PendingLaunch {
                cancelled: AtomicBool::new(false),
                wake: Notify::new(),
            });
            map.insert(binding, BindingSlot::Launching(pending.clone()));
            let guard = LaunchSlotGuard {
                table: self.table.clone(),
                binding,
                pending: pending.clone(),
                slot: Some(permit),
            };
            (pending, guard)
        };

        let notified = pending.wake.notified();
        if pending.cancelled.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }
        let process = tokio::select! {
            biased;
            () = notified => return Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                self.factory.launch(self.registration.clone()),
            ) => result.map_err(|_| timeout())??,
        };

        // Atomically verify cancellation and transition `Launching` -> `Installed`
        // under the same `table` lock used by `interrupt_run` / `close_run`.
        let mut map = self.table.lock().map_err(|_| {
            process.terminate();
            rejected()
        })?;
        let still_ours = matches!(
            map.get(&binding),
            Some(BindingSlot::Launching(existing)) if Arc::ptr_eq(existing, &pending)
        );
        if pending.cancelled.load(Ordering::Acquire) || !still_ours {
            drop(map);
            process.terminate();
            return Err(ProviderError::Cancelled);
        }
        let permit = launch_guard.slot.take().ok_or_else(|| {
            process.terminate();
            rejected()
        })?;
        let entry = Arc::new(Entry {
            _slot: permit,
            process: Arc::new(process),
            active: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            interrupt_wake: Notify::new(),
        });
        map.insert(binding, BindingSlot::Installed(entry.clone()));
        Ok(entry)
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
        if entry.is_terminated() || entry.active.swap(true, Ordering::AcqRel) {
            return Err(rejected());
        }
        let guard = TurnGuard {
            table: self.table.clone(),
            binding,
            entry: entry.clone(),
            complete: false,
        };
        let notified = entry.interrupt_notified();
        if entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        let init = tokio::select! {
            biased;
            () = notified => Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                entry.process.process().initialize(),
            ) => result.map_err(|_| timeout()).and_then(|r| r),
        };
        if let Err(error) = init {
            // Dropping `guard` kills the tree and removes the exact entry from `table`.
            drop(guard);
            return Err(error);
        }
        if entry.is_terminated() {
            drop(guard);
            return Err(ProviderError::Cancelled);
        }
        Ok(guard)
    }
}
