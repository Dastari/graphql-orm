//! Process-slot pool, linearized launch admission/cancellation, context
//! validation, and turn guards.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use agql_auth::Clock;
use tokio::sync::Notify;
use uuid::Uuid;

use super::deletion::{AiClaudeCodeDeletionService, blocking};
use super::process::{AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory};
use super::registration::AiClaudeCodeRegistration;
use super::retained::AiClaudeCodeSessionLaunch;
use super::retained_store::{self, SessionLock};
use super::version_readiness::AiClaudeCodeVersionReadiness;
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiOpenedProviderSession, AiProviderRunBinding, AiProviderSessionActivation, ModelRequest,
    ProviderError, ProviderKind, ProviderRequestContext,
};

pub(super) fn rejected() -> ProviderError {
    ProviderError::Rejected
}

pub(super) fn timeout() -> ProviderError {
    ProviderError::Classified(crate::AiProviderFailureCategory::Timeout)
}

/// Run-scoped session IDs remembered for [`AiClaudeCodeProvider::excluded_session_ids`].
const MAXIMUM_REMEMBERED_RUN_SESSIONS: usize = 4_096;

/// How a process slot is to be filled.
#[derive(Clone, Copy)]
pub(super) enum Launch {
    RunScoped,
    CreateRetained,
    ResumeRetained(Uuid),
}

pub(super) struct RetainedEntry {
    pub(super) session_id: Uuid,
    /// Created by this entry and not yet prompted.
    pub(super) newly_created: AtomicBool,
    pub(super) lock: SessionLock,
}

pub(super) struct Entry {
    _slot: tokio::sync::OwnedSemaphorePermit,
    pub(super) process: Arc<AiClaudeCodeLaunchedProcess>,
    // Declared after `process`: the tree is killed before the hold on the
    // session's storage ends.
    pub(super) retained: Option<RetainedEntry>,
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
    pub(super) run_sessions: Arc<SyncMutex<VecDeque<String>>>,
    pub(super) complete: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.entry.active.store(false, Ordering::Release);
        if self.entry.retained.is_none()
            && let Some(session_id) = self.entry.process.process().session_id()
            && let Ok(mut seen) = self.run_sessions.lock()
            && !seen.contains(&session_id)
        {
            if seen.len() >= MAXIMUM_REMEMBERED_RUN_SESSIONS {
                seen.pop_front();
            }
            seen.push_back(session_id);
        }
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

/// Claude Code local harness provider (`BrokerOnly`).
///
/// Run-scoped (`--no-session-persistence`) by default. A registration with
/// [`AiClaudeCodeRegistration::with_retained_sessions`] instead keeps one
/// Claude Code session per provider session and launches a new process for
/// each turn.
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
    pub(super) run_sessions: Arc<SyncMutex<VecDeque<String>>>,
}

impl AiClaudeCodeProvider {
    /// Constructs a bounded provider; a non-admitting factory remains
    /// disabled.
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
            run_sessions: Arc::new(SyncMutex::new(VecDeque::new())),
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
        self.factory_admits() && self.version_readiness().is_ready()
    }

    fn factory_admits(&self) -> bool {
        self.factory.admits(&self.registration)
            && (self.registration.retained_sessions().is_none()
                || (self.factory.admits_retained_sessions(&self.registration)
                    && self.factory.applies_session_environment(&self.registration)))
    }

    /// Claude Code session IDs whose usage this provider accounts for.
    ///
    /// Pass these as `excluded_session_ids` to a local transcript scan so that
    /// turns already metered here are not counted a second time. Contains
    /// every retained session that still has a working directory, read from
    /// the registered storage and therefore complete after a restart, and the
    /// most recent run-scoped sessions of this provider instance. Run-scoped
    /// sessions are launched with `--no-session-persistence` and should have
    /// no transcript; they are listed as a precaution.
    ///
    /// Take the set immediately before each scan, and combine the sets of all
    /// providers that share the scanned config root. A session created while
    /// the scan runs is not in it: take the set again afterwards and drop the
    /// scan's records of those sessions as well.
    ///
    /// # Errors
    ///
    /// Fails when the retained storage cannot be read or is not marked. Do not
    /// scan in that case: an incomplete set double-counts usage.
    pub async fn excluded_session_ids(&self) -> Result<BTreeSet<String>, ProviderError> {
        let mut sessions = match self.registration.retained_sessions() {
            Some(retained) => {
                let retained = retained.clone();
                blocking(move || retained_store::list(&retained)).await?
            }
            None => BTreeSet::new(),
        };
        let seen = self.run_sessions.lock().map_err(|_| rejected())?;
        sessions.extend(seen.iter().cloned());
        Ok(sessions)
    }

    /// Creates the deletion adapter for this provider's retained sessions.
    ///
    /// # Errors
    ///
    /// Rejects a run-scoped registration, which keeps no sessions.
    pub fn deletion_service(
        &self,
        clock: Arc<dyn Clock>,
    ) -> Result<AiClaudeCodeDeletionService, ProviderError> {
        AiClaudeCodeDeletionService::new(self.registration.clone(), clock)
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
        launch: Launch,
    ) -> Result<Arc<Entry>, AdmissionRefusal> {
        self.check_admission()?;
        // Both capacity checks come before the binding is entered in `table`,
        // the storage is opened or a process is launched.
        let full = || AdmissionRefusal::at_capacity(matches!(launch, Launch::ResumeRetained(_)));

        // Single linearized admission check + pending reservation under `table`.
        let (pending, mut launch_guard) = {
            let mut map = self.table.lock().map_err(|_| rejected())?;
            if let Some(slot) = map.get(&binding) {
                return match slot {
                    BindingSlot::Installed(entry) => {
                        if entry.is_terminated() {
                            map.remove(&binding);
                            Err(rejected().into())
                        } else if !matches!(launch, Launch::RunScoped) {
                            Err(rejected().into())
                        } else {
                            Ok(entry.clone())
                        }
                    }
                    BindingSlot::Launching(_) => Err(rejected().into()),
                };
            }
            if map.len() >= self.maximum_processes
                || map
                    .keys()
                    .any(|b| b.owner_fingerprint() == binding.owner_fingerprint())
            {
                return Err(full());
            }
            let permit = self.slots.clone().try_acquire_owned().map_err(|_| full())?;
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
            return Err(ProviderError::Cancelled.into());
        }
        let (process, retained) = tokio::select! {
            biased;
            () = notified => return Err(ProviderError::Cancelled.into()),
            result = tokio::time::timeout(self.startup_timeout, self.launch(launch))
                => result.map_err(|_| timeout())??,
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
            return Err(ProviderError::Cancelled.into());
        }
        let permit = launch_guard.slot.take().ok_or_else(|| {
            process.terminate();
            rejected()
        })?;
        let entry = Arc::new(Entry {
            _slot: permit,
            process: Arc::new(process),
            retained,
            active: AtomicBool::new(false),
            interrupted: AtomicBool::new(false),
            interrupt_wake: Notify::new(),
        });
        map.insert(binding, BindingSlot::Installed(entry.clone()));
        Ok(entry)
    }

    /// Launches one process and, for a retained session, first takes the
    /// exclusive hold on its storage.
    async fn launch(
        &self,
        launch: Launch,
    ) -> Result<(AiClaudeCodeLaunchedProcess, Option<RetainedEntry>), AdmissionRefusal> {
        let (session_id, resumes) = match launch {
            Launch::RunScoped => {
                let process = self.factory.launch(self.registration.clone()).await?;
                return Ok((process, None));
            }
            Launch::CreateRetained => (Uuid::new_v4(), false),
            Launch::ResumeRetained(session_id) => (session_id, true),
        };
        let storage = self
            .registration
            .retained_sessions()
            .ok_or(ProviderError::Unsupported)?
            .clone();
        let exact = AiClaudeCodeSessionLaunch::new(&self.registration, session_id, resumes)?;
        let lock = blocking(move || {
            if resumes {
                retained_store::open(&storage, session_id)
            } else {
                retained_store::create(&storage, session_id).map_err(AdmissionRefusal::from)
            }
        })
        .await?;
        let expected = exact.session_id().to_owned();
        let process = self
            .factory
            .launch_retained(self.registration.clone(), exact)
            .await?;
        // A process that is not pinned to this session would not notice
        // Claude Code continuing a different one.
        if process.process().session_id().as_deref() != Some(expected.as_str()) {
            process.terminate();
            return Err(rejected().into());
        }
        Ok((
            process,
            Some(RetainedEntry {
                session_id,
                newly_created: AtomicBool::new(false),
                lock,
            }),
        ))
    }

    pub(super) fn check_admission(&self) -> Result<(), ProviderError> {
        if let Some(refusal) = self.version_readiness().launch_refusal() {
            return Err(ProviderError::LaunchRefused(refusal));
        }
        if !self.factory_admits() {
            return Err(ProviderError::Unsupported);
        }
        Ok(())
    }

    /// Checks the opened session against this registration and the exact run.
    pub(super) fn validate_session(
        &self,
        session: &AiOpenedProviderSession,
        binding: &AiProviderRunBinding,
    ) -> Result<(), ProviderError> {
        let claim = session.claim();
        self.registration.session_id(session.cursor())?;
        if !self.registration.matches(claim.descriptor())
            || claim.session_id() != binding.session_id()
            || claim.run_id() != binding.run_id()
            || claim.attempt_id() != binding.attempt_id()
            || claim.run_lease_generation() != binding.lease_generation()
            || !binding.matches_principal_reference(&claim.principal_reference)
        {
            return Err(rejected());
        }
        Ok(())
    }

    pub(super) fn validate_context(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<AiProviderRunBinding, ProviderError> {
        self.check_admission()?;
        // A run-scoped registration takes no provider session, and a retained
        // one never falls back to a run-scoped turn.
        if context.provider_session().is_some() != self.registration.retained_sessions().is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.registration.validate_request(request)?;
        // An approved outcome continues the session that asked for it.
        if request.native_approved_outcome_hash().is_some()
            && context.provider_session().is_none_or(|session| {
                session.activation() != AiProviderSessionActivation::ExistingRetained
            })
        {
            return Err(rejected());
        }
        context.validate_request(&ProviderKind::LocalHarness, request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            request,
            self.registration.provider_profile_id(),
        )?;
        let binding = context.run_binding().ok_or_else(rejected)?;
        if let Some(session) = context.provider_session() {
            self.validate_session(session, &binding)?;
        }
        Ok(binding)
    }

    pub(super) fn guard(&self, binding: AiProviderRunBinding, entry: Arc<Entry>) -> TurnGuard {
        TurnGuard {
            table: self.table.clone(),
            binding,
            entry,
            run_sessions: self.run_sessions.clone(),
            complete: false,
        }
    }

    /// Entry whose empty session this provider created for the same run.
    pub(super) fn created_entry(
        &self,
        binding: &AiProviderRunBinding,
        session_id: Uuid,
    ) -> Result<Arc<Entry>, ProviderError> {
        let map = self.table.lock().map_err(|_| rejected())?;
        match map.get(binding) {
            Some(BindingSlot::Installed(entry))
                if entry.retained.as_ref().is_some_and(|retained| {
                    retained.session_id == session_id
                        && retained.newly_created.swap(false, Ordering::AcqRel)
                }) =>
            {
                Ok(entry.clone())
            }
            _ => Err(rejected()),
        }
    }

    /// Runs the pre-dispatch handshake, stopping early on an interrupt.
    pub(super) async fn initialize(&self, entry: &Entry) -> Result<(), ProviderError> {
        let notified = entry.interrupt_notified();
        if entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        tokio::select! {
            biased;
            () = notified => Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                entry.process.process().initialize(),
            ) => result.map_err(|_| timeout()).and_then(|r| r),
        }?;
        if entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        Ok(())
    }

    pub(super) async fn activate(
        &self,
        binding: AiProviderRunBinding,
        session: Option<&AiOpenedProviderSession>,
    ) -> Result<TurnGuard, AdmissionRefusal> {
        let (entry, initialized) = match session {
            None => (self.entry(binding, Launch::RunScoped).await?, false),
            Some(session) => {
                let session_id = self.registration.session_id(session.cursor())?;
                match session.activation() {
                    AiProviderSessionActivation::NewlyBoundEmpty => {
                        (self.created_entry(&binding, session_id)?, true)
                    }
                    AiProviderSessionActivation::ExistingRetained => (
                        self.entry(binding, Launch::ResumeRetained(session_id))
                            .await?,
                        false,
                    ),
                }
            }
        };
        if entry.is_terminated() || entry.active.swap(true, Ordering::AcqRel) {
            return Err(rejected().into());
        }
        // Dropping `guard` kills the tree and removes the exact entry from `table`.
        let guard = self.guard(binding, entry.clone());
        if !initialized {
            self.initialize(&entry).await?;
        }
        Ok(guard)
    }
}
