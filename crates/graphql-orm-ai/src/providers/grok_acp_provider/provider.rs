//! Process-slot pool, launch admission, context validation, and turn guards.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use agql_auth::Clock;
use tokio::sync::Mutex;

use super::deletion::AiGrokAcpDeletionService;
use super::process::{AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory};
use super::registration::AiGrokAcpRegistration;
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiOpenedProviderSession, AiProviderRunBinding, AiProviderSessionCursor, ModelRequest,
    ProviderError, ProviderKind, ProviderRequestContext,
};

pub(super) fn rejected() -> ProviderError {
    ProviderError::Rejected
}

pub(super) fn timeout() -> ProviderError {
    ProviderError::Classified(crate::AiProviderFailureCategory::Timeout)
}

pub(super) struct Entry {
    _slot: tokio::sync::OwnedSemaphorePermit,
    pub(super) process: Arc<AiGrokAcpLaunchedProcess>,
    pub(super) cursor: Mutex<Option<AiProviderSessionCursor>>,
    pub(super) newly_created: AtomicBool,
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

/// Grok ACP provider using the existing fenced coordinator and session service.
/// No process is admitted until its factory proves the exact closed registration.
pub struct AiGrokAcpProvider {
    pub(super) registration: Arc<AiGrokAcpRegistration>,
    pub(super) factory: Arc<dyn AiGrokAcpProcessFactory>,
    pub(super) entries: Mutex<BTreeMap<AiProviderRunBinding, Arc<Entry>>>,
    launches: Mutex<()>,
    pub(super) pending: SyncMutex<BTreeMap<AiProviderRunBinding, Arc<PendingLaunch>>>,
    maximum_processes: usize,
    pub(super) slots: Arc<tokio::sync::Semaphore>,
    pub(super) turn_timeout: Duration,
    pub(super) startup_timeout: Duration,
}

impl AiGrokAcpProvider {
    /// Constructs a bounded provider; a non-admitting factory remains disabled.
    ///
    /// # Errors
    /// Rejects zero/over-64 process capacity or turn timeouts over one hour.
    pub fn new(
        registration: Arc<AiGrokAcpRegistration>,
        factory: Arc<dyn AiGrokAcpProcessFactory>,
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
        })
    }

    /// Whether exact-version launcher and protocol acceptance is proven.
    pub fn is_admitted(&self) -> bool {
        self.registration.retained_namespace().is_some() && self.factory.admits(&self.registration)
    }

    /// Entry of a run that does not resume a stored session.
    pub(super) async fn entry(
        &self,
        binding: AiProviderRunBinding,
    ) -> Result<Arc<Entry>, ProviderError> {
        self.admit(binding, false).await.map_err(Into::into)
    }

    async fn admit(
        &self,
        binding: AiProviderRunBinding,
        resumes_stored_session: bool,
    ) -> Result<Arc<Entry>, AdmissionRefusal> {
        if !self.is_admitted() {
            return Err(ProviderError::Unsupported.into());
        }
        {
            let entries = self.entries.lock().await;
            if let Some(entry) = entries.get(&binding) {
                if entry.process.is_killed() {
                    return Err(rejected().into());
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
                return Err(rejected().into());
            }
            all.insert(binding, pending.clone());
        }
        let _pending_guard = PendingGuard {
            pending: &self.pending,
            binding,
        };
        // Serialize admission without blocking cancellation/close of existing runs.
        let _launch = tokio::time::timeout(self.startup_timeout, self.launches.lock())
            .await
            .map_err(|_| timeout())?;
        let entries = self.entries.lock().await;
        if let Some(entry) = entries.get(&binding) {
            if entry.process.is_killed() {
                return Err(rejected().into());
            }
            return Ok(entry.clone());
        }
        // Both capacity checks come before the launch, and a session is only
        // resumed inside a launched process.
        let full = || AdmissionRefusal::at_capacity(resumes_stored_session);
        if entries.len() >= self.maximum_processes
            || entries
                .keys()
                .filter(|b| b.owner_fingerprint() == binding.owner_fingerprint())
                .count()
                >= 1
        {
            return Err(full());
        }
        drop(entries);
        let slot = self.slots.clone().try_acquire_owned().map_err(|_| full())?;
        if pending.cancelled.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled.into());
        }
        let process = tokio::select! {
            _ = pending.wake.notified() => return Err(ProviderError::Cancelled.into()),
            result = tokio::time::timeout(self.startup_timeout, self.factory.launch(self.registration.clone())) => result.map_err(|_| timeout())??,
        };
        let entry = Arc::new(Entry {
            _slot: slot,
            process: Arc::new(process),
            cursor: Mutex::new(None),
            newly_created: AtomicBool::new(false),
            active: AtomicBool::new(false),
        });
        let mut entries = self.entries.lock().await;
        if pending.cancelled.load(Ordering::Acquire) {
            entry.process.terminate();
            return Err(ProviderError::Cancelled.into());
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
        if !self.is_admitted() {
            return Err(ProviderError::Unsupported);
        }
        self.registration.validate_request(request)?;
        context.validate_request(&ProviderKind::LocalHarness, request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            request,
            self.registration.provider_profile_id(),
        )?;
        let binding = context.run_binding().ok_or_else(rejected)?;
        let session = context.provider_session().ok_or_else(rejected)?;
        if request.native_approved_outcome_hash().is_some()
            && session.activation() != crate::AiProviderSessionActivation::ExistingRetained
        {
            return Err(ProviderError::Rejected);
        }

        let claim = session.claim();
        if !self.registration.matches(claim.descriptor())
            || session.cursor().kind() != self.registration.cursor_kind()
            || claim.session_id() != binding.session_id()
            || claim.run_id() != binding.run_id()
            || claim.attempt_id() != binding.attempt_id()
            || claim.run_lease_generation() != binding.lease_generation()
            || !binding.matches_principal_reference(&claim.principal_reference)
        {
            return Err(rejected());
        }
        Ok(binding)
    }

    pub(super) async fn activate(
        &self,
        binding: AiProviderRunBinding,
        session: &AiOpenedProviderSession,
    ) -> Result<TurnGuard, AdmissionRefusal> {
        let resumes_stored_session =
            session.activation() == crate::AiProviderSessionActivation::ExistingRetained;
        let entry = self.admit(binding, resumes_stored_session).await?;
        if entry.active.swap(true, Ordering::AcqRel) {
            return Err(rejected().into());
        }
        let guard = TurnGuard {
            entry: entry.clone(),
            complete: false,
        };
        let result = async {
            let mut cursor = entry.cursor.lock().await;
            match session.activation() {
                crate::AiProviderSessionActivation::NewlyBoundEmpty => {
                    if cursor.as_ref() != Some(session.cursor())
                        || !entry.newly_created.swap(false, Ordering::AcqRel)
                    {
                        return Err(rejected());
                    }
                }
                crate::AiProviderSessionActivation::ExistingRetained => {
                    if cursor.is_some() {
                        return Err(rejected());
                    }
                    entry
                        .process
                        .process()
                        .resume_session(session.cursor())
                        .await?;
                    *cursor = Some(session.cursor().clone());
                }
            }
            Ok(())
        };
        if let Err(error) = tokio::time::timeout(self.startup_timeout, result)
            .await
            .map_err(|_| timeout())
            .and_then(|r| r)
        {
            entry.process.terminate();
            entry.active.store(false, Ordering::Release);
            return Err(error.into());
        }
        Ok(guard)
    }

    /// Creates the provider-neutral retained-session maintenance adapter.
    pub fn deletion_service(self: &Arc<Self>, clock: Arc<dyn Clock>) -> AiGrokAcpDeletionService {
        AiGrokAcpDeletionService::new(self.clone(), clock)
    }
}
