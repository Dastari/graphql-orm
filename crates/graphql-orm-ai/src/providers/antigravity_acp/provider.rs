//! Interactive human-only authorization grants, single-instance OS-user
//! admission, and `AiProvider` implementation for Antigravity ACP.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Notify;

use super::launch::{
    AntigravityKillHandle, AntigravityLauncher, AntigravityProductionLauncher,
    AntigravityUserLeaseGuard,
};
use super::profile::{AntigravityPromptInput, AntigravityWireSession, PreparedAntigravitySession};
use super::registration::{AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpRegistration};
use crate::provider_run::provider_run_owner_fingerprint;
use crate::{
    AiCapabilityDeliveryMode, AiHarnessDriverKind, AiProvider, AiProviderDispatchOutcome,
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, AiRunId, AiRunLease, AiScope, AiSessionId,
    AiUsageRecordingDetails, ModelRequest, ProviderAdapterId, ProviderCapabilities,
    ProviderDynamicToolResponder, ProviderError, ProviderEvent, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

/// Maximum TTL accepted for one-use interactive human authorization grants (5 minutes).
const MAX_INTERACTIVE_GRANT_TTL: Duration = Duration::from_secs(300);

/// Default startup timeout for handshake and session opening.
const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded timeout for `session/cancel` before process-group kill.
const DEFAULT_CANCEL_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum number of distinct run keys tracked in the process-wide
/// single-prompt consumed-run ledger.
///
/// Recorded keys are shared across all [`AiAntigravityAcpProvider`] and
/// [`AiAntigravityInteractiveGrantService`] instances in the process and are
/// never silently evicted or wall-clock expired (a renewed run lease in
/// [`crate::OrmAiRunService`] can outlive a single turn timeout). Once this
/// bounded capacity is reached, further distinct bindings fail closed with
/// [`ProviderError::Rejected`] rather than forgetting an existing binding.
const MAX_CONSUMED_RUN_ENTRIES: usize = 4096;

struct UiSessionState {
    active: AtomicBool,
    disconnect_wake: Notify,
    bound_terminators: SyncMutex<Vec<Weak<dyn AntigravityKillHandle>>>,
}

impl UiSessionState {
    fn new() -> Self {
        Self {
            active: AtomicBool::new(true),
            disconnect_wake: Notify::new(),
            bound_terminators: SyncMutex::new(Vec::new()),
        }
    }

    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn disconnect(&self) {
        self.active.store(false, Ordering::SeqCst);
        self.disconnect_wake.notify_waiters();
        let handles: Vec<Arc<dyn AntigravityKillHandle>> = self
            .bound_terminators
            .lock()
            .map(|mut list| {
                let mut live = Vec::new();
                list.retain(|weak| {
                    if let Some(strong) = weak.upgrade() {
                        live.push(strong);
                        true
                    } else {
                        false
                    }
                });
                live
            })
            .unwrap_or_default();
        for kill in handles {
            if !kill.is_killed() {
                kill.terminate();
            }
        }
    }

    fn bind_kill_handle(&self, kill: &Arc<dyn AntigravityKillHandle>) {
        if let Ok(mut list) = self.bound_terminators.lock() {
            list.retain(|weak| weak.strong_count() > 0);
            list.push(Arc::downgrade(kill));
        }
        if !self.is_active() && !kill.is_killed() {
            kill.terminate();
        }
    }

    fn disconnect_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.disconnect_wake.notified()
    }
}

/// Read-only observer for an [`AiAntigravityUiSessionHandle`].
///
/// Held internally by [`AiAntigravityInteractiveGrant`]s and active
/// [`AiAntigravityAcpProvider`] turns so the provider observes disconnection
/// and terminates bound processes without extending the lifetime of the host's
/// foreground UI handle. Dropping an observer does **not** disconnect the UI
/// session; disconnecting or dropping the owning
/// [`AiAntigravityUiSessionHandle`] immediately revokes every observer.
#[derive(Clone)]
pub struct AiAntigravityUiSessionObserver {
    state: Arc<UiSessionState>,
}

impl std::fmt::Debug for AiAntigravityUiSessionObserver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityUiSessionObserver")
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

impl AiAntigravityUiSessionObserver {
    /// Returns whether the owning foreground human UI session is still active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    pub(crate) fn bind_kill_handle(&self, kill: &Arc<dyn AntigravityKillHandle>) {
        self.state.bind_kill_handle(kill);
    }

    pub(crate) fn disconnect_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.state.disconnect_notified()
    }
}

/// Host-owned handle for one active foreground human UI session.
///
/// Intentionally **not** `Clone`. Calling [`Self::disconnect`] or **dropping**
/// this handle immediately revokes all interactive authorization grants bound
/// to the UI session, wakes any active Antigravity ACP run, and synchronously
/// terminates every bound child process group without waiting for
/// `turn_timeout`.
///
/// Pass `&handle` to [`AiAntigravityInteractiveGrant::new`] /
/// [`AiAntigravityInteractiveGrant::for_run_lease`] (or obtain a read-only
/// [`AiAntigravityUiSessionObserver`] via [`Self::observer`]) so grants and
/// active runs observe disconnect without keeping the UI session alive.
pub struct AiAntigravityUiSessionHandle {
    state: Arc<UiSessionState>,
}

impl std::fmt::Debug for AiAntigravityUiSessionHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityUiSessionHandle")
            .field("active", &self.is_active())
            .finish_non_exhaustive()
    }
}

impl AiAntigravityUiSessionHandle {
    /// Creates an active UI session handle for one foreground human connection.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: Arc::new(UiSessionState::new()),
        }
    }

    /// Returns whether the foreground human UI session is still connected.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Creates a read-only [`AiAntigravityUiSessionObserver`] tied to this
    /// host handle's lifecycle. Dropping observers never disconnects this
    /// handle.
    #[must_use]
    pub fn observer(&self) -> AiAntigravityUiSessionObserver {
        AiAntigravityUiSessionObserver {
            state: self.state.clone(),
        }
    }

    /// Revokes interactive authority for this UI session, notifies all
    /// listeners immediately, and synchronously terminates any bound active
    /// Antigravity ACP child process.
    pub fn disconnect(&self) {
        self.state.disconnect();
    }
}

impl Drop for AiAntigravityUiSessionHandle {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl Default for AiAntigravityUiSessionHandle {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct GrantKey {
    session_id: AiSessionId,
    run_id: AiRunId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    owner_fingerprint: [u8; 32],
}

impl GrantKey {
    const fn from_binding(binding: AiProviderRunBinding) -> Self {
        Self {
            session_id: binding.session_id(),
            run_id: binding.run_id(),
            attempt_id: binding.attempt_id(),
            lease_generation: binding.lease_generation(),
            owner_fingerprint: binding.owner_fingerprint(),
        }
    }

    const fn run_key(self) -> RunKey {
        RunKey {
            session_id: self.session_id,
            run_id: self.run_id,
            attempt_id: self.attempt_id,
            lease_generation: self.lease_generation,
        }
    }
}

/// Short-lived, one-use interactive human authorization grant bound to one
/// authenticated human principal (`UserSession`), [`AiScope`], session, run,
/// attempt, lease generation, adapter, canonical input digest, and live
/// foreground UI session.
///
/// Intentionally **not** `Clone` and backed by an internal one-shot atomic
/// consumption token so a grant can never be copied, re-issued, or consumed
/// twice. Hosts pre-issue this grant before dispatch using public inputs
/// ([`Self::new`] or [`Self::for_run_lease`]) while retaining ownership of the
/// host [`AiAntigravityUiSessionHandle`], and register the grant in
/// [`AiAntigravityInteractiveGrantService`].
pub struct AiAntigravityInteractiveGrant {
    key: GrantKey,
    scope: AiScope,
    adapter_id: ProviderAdapterId,
    input_digest: String,
    ui_session: AiAntigravityUiSessionObserver,
    expires_at: Instant,
    consumed: Arc<AtomicBool>,
}

impl std::fmt::Debug for AiAntigravityInteractiveGrant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityInteractiveGrant")
            .field("adapter_id", &self.adapter_id)
            .field("ui_active", &self.ui_session.is_active())
            .finish_non_exhaustive()
    }
}

impl AiAntigravityInteractiveGrant {
    /// Constructs a validated short-lived interactive human authorization grant
    /// from public host inputs so a host can pre-issue the grant before
    /// provider dispatch.
    ///
    /// Requires an interactive human `UserSession` principal (API tokens and
    /// empty subjects are refused), non-nil session/run/attempt identifiers, a
    /// positive `lease_generation`, a valid [`AiScope`], exact adapter
    /// `local_harness:acp:antigravity`, a valid SHA-256 `input_digest`, an
    /// active `ui_session`, and `0 < ttl <= 5 minutes`.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when any argument violates
    /// interactive human-only grant invariants.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        principal: &agql_auth::PrincipalReference,
        scope: AiScope,
        session_id: AiSessionId,
        run_id: AiRunId,
        attempt_id: uuid::Uuid,
        lease_generation: i64,
        adapter_id: ProviderAdapterId,
        input_digest: String,
        ui_session: &AiAntigravityUiSessionHandle,
        ttl: Duration,
    ) -> Result<Self, ProviderError> {
        if principal.kind != agql_auth::PrincipalReferenceKind::UserSession
            || principal.subject.trim().is_empty()
            || scope.kind.trim().is_empty()
            || scope.id.trim().is_empty()
            || session_id.0.is_nil()
            || run_id.0.is_nil()
            || attempt_id.is_nil()
            || lease_generation <= 0
            || ttl.is_zero()
            || ttl > MAX_INTERACTIVE_GRANT_TTL
            || adapter_id.kind() != &ProviderKind::LocalHarness
            || adapter_id.profile_id() != Some(AI_ANTIGRAVITY_ACP_PROFILE_ID)
            || !crate::valid_sha256(&input_digest)
            || !ui_session.is_active()
        {
            return Err(ProviderError::InvalidRequest);
        }
        let key = GrantKey {
            session_id,
            run_id,
            attempt_id,
            lease_generation,
            owner_fingerprint: provider_run_owner_fingerprint(principal),
        };
        Ok(Self {
            key,
            scope,
            adapter_id,
            input_digest,
            ui_session: ui_session.observer(),
            expires_at: Instant::now() + ttl,
            consumed: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Convenience constructor pre-issuing a short-lived interactive human
    /// authorization grant directly from a claimed [`AiRunLease`] and
    /// [`AiScope`].
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when the lease principal is
    /// not a `UserSession` or any grant invariant fails.
    pub fn for_run_lease(
        lease: &AiRunLease,
        scope: AiScope,
        adapter_id: ProviderAdapterId,
        input_digest: String,
        ui_session: &AiAntigravityUiSessionHandle,
        ttl: Duration,
    ) -> Result<Self, ProviderError> {
        Self::new(
            lease.principal_reference(),
            scope,
            lease.session_id(),
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            adapter_id,
            input_digest,
            ui_session,
            ttl,
        )
    }

    /// Owning durable AI session identifier.
    #[must_use]
    pub const fn session_id(&self) -> AiSessionId {
        self.key.session_id
    }

    /// Durable AI run identifier.
    #[must_use]
    pub const fn run_id(&self) -> AiRunId {
        self.key.run_id
    }

    /// Exact worker attempt identifier.
    #[must_use]
    pub const fn attempt_id(&self) -> uuid::Uuid {
        self.key.attempt_id
    }

    /// Exact monotonic run lease generation.
    #[must_use]
    pub const fn lease_generation(&self) -> i64 {
        self.key.lease_generation
    }

    /// Tenant/organization [`AiScope`] bound to this grant.
    #[must_use]
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact adapter identity (`local_harness:acp:antigravity`).
    #[must_use]
    pub fn adapter_id(&self) -> &ProviderAdapterId {
        &self.adapter_id
    }

    /// Canonical SHA-256 input digest bound to this grant.
    #[must_use]
    pub fn input_digest(&self) -> &str {
        &self.input_digest
    }

    /// Foreground UI session observer bound to this grant.
    #[must_use]
    pub fn ui_session(&self) -> &AiAntigravityUiSessionObserver {
        &self.ui_session
    }
}

/// Exact dispatch metadata presented to [`AiAntigravityInteractiveAuthorizer`]
/// at final dispatch time to atomically consume one human interactive grant.
#[derive(Clone, Debug)]
pub struct AiAntigravityInteractiveGrantRequest {
    /// Exact run binding (carrying principal owner fingerprint, session, run,
    /// attempt, and lease generation).
    pub binding: AiProviderRunBinding,
    /// Exact tenant/organization scope from the authorized inference manifest.
    pub scope: AiScope,
    /// Exact session ID.
    pub session_id: AiSessionId,
    /// Exact adapter identity (`local_harness:acp:antigravity`).
    pub adapter_id: ProviderAdapterId,
    /// Canonical SHA-256 digest of the dispatched input, model, and broker surface.
    pub input_digest: String,
}

/// Trusted host service that atomically verifies and consumes a short-lived,
/// one-use human interactive authorization grant at final dispatch.
///
/// Called by [`AiAntigravityAcpProvider`] on **every** dispatch path (including
/// direct `AiProvider::stream` / `AiProvider::dispatch` calls) so no caller can
/// bypass interactive human-in-the-loop admission.
#[async_trait]
pub trait AiAntigravityInteractiveAuthorizer: Send + Sync {
    /// Atomically verifies and consumes a single-use human interactive grant
    /// matching `request`, returning the bound [`AiAntigravityUiSessionObserver`]
    /// so UI disconnection or host-handle drop immediately revokes and
    /// terminates the running process.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing, mismatched, expired, or
    /// already-consumed grants, or [`ProviderError::Cancelled`] when the bound
    /// UI session has disconnected.
    async fn consume_interactive_grant(
        &self,
        request: &AiAntigravityInteractiveGrantRequest,
    ) -> Result<AiAntigravityUiSessionObserver, ProviderError>;
}

/// Built-in host-owned one-use interactive grant registry implementing
/// [`AiAntigravityInteractiveAuthorizer`].
///
/// Shares the process-wide single-prompt consumed-run ledger with
/// [`AiAntigravityAcpProvider`], refusing grant issuance and consumption for
/// any active or already-consumed run binding (and failing closed when the
/// bounded ledger is at capacity).
pub struct AiAntigravityInteractiveGrantService {
    grants: SyncMutex<BTreeMap<GrantKey, AiAntigravityInteractiveGrant>>,
    ledger: Arc<ConsumedRunLedger>,
}

impl Default for AiAntigravityInteractiveGrantService {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for AiAntigravityInteractiveGrantService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityInteractiveGrantService")
            .finish_non_exhaustive()
    }
}

impl AiAntigravityInteractiveGrantService {
    /// Creates an empty interactive grant service backed by the process-wide
    /// single-prompt consumed-run ledger.
    #[must_use]
    pub fn new() -> Self {
        Self {
            grants: SyncMutex::new(BTreeMap::new()),
            ledger: process_consumed_run_ledger(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_ledger_for_test(ledger: Arc<ConsumedRunLedger>) -> Self {
        Self {
            grants: SyncMutex::new(BTreeMap::new()),
            ledger,
        }
    }

    /// Registers one short-lived single-use grant for a foreground human prompt.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] if a grant for the same run binding
    /// already exists, the run binding is already active or consumed in the
    /// process-wide single-prompt ledger, the bounded ledger is at capacity,
    /// the grant is already expired, or the bound UI session is already
    /// disconnected.
    pub fn issue_grant(&self, grant: AiAntigravityInteractiveGrant) -> Result<(), ProviderError> {
        if grant.consumed.load(Ordering::SeqCst)
            || !grant.ui_session.is_active()
            || Instant::now() >= grant.expires_at
        {
            return Err(ProviderError::Rejected);
        }
        self.ledger.check_admission(&grant.key.run_key())?;
        let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
        // Prune expired or disconnected entries opportunistically.
        let now = Instant::now();
        guard.retain(|_, existing| {
            !existing.consumed.load(Ordering::SeqCst)
                && existing.expires_at > now
                && existing.ui_session.is_active()
        });
        if guard.contains_key(&grant.key) {
            return Err(ProviderError::Rejected);
        }
        guard.insert(grant.key, grant);
        Ok(())
    }
}

#[async_trait]
impl AiAntigravityInteractiveAuthorizer for AiAntigravityInteractiveGrantService {
    async fn consume_interactive_grant(
        &self,
        request: &AiAntigravityInteractiveGrantRequest,
    ) -> Result<AiAntigravityUiSessionObserver, ProviderError> {
        let lookup_key = GrantKey::from_binding(request.binding);
        let grant = {
            let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
            guard.remove(&lookup_key)
        }
        .ok_or(ProviderError::Rejected)?;

        if grant.consumed.swap(true, Ordering::SeqCst) {
            return Err(ProviderError::Rejected);
        }
        self.ledger.check_admission(&lookup_key.run_key())?;
        if !grant.ui_session.is_active() {
            return Err(ProviderError::Cancelled);
        }
        if Instant::now() >= grant.expires_at {
            return Err(ProviderError::Rejected);
        }
        if grant.key != lookup_key
            || grant.key.session_id != request.session_id
            || grant.scope != request.scope
            || grant.adapter_id != request.adapter_id
            || grant.input_digest != request.input_digest
        {
            return Err(ProviderError::Rejected);
        }
        Ok(grant.ui_session)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct RunKey {
    session_id: AiSessionId,
    run_id: AiRunId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
}

impl RunKey {
    const fn from_binding(binding: &AiProviderRunBinding) -> Self {
        Self {
            session_id: binding.session_id(),
            run_id: binding.run_id(),
            attempt_id: binding.attempt_id(),
            lease_generation: binding.lease_generation(),
        }
    }
}

struct ActiveRunEntry {
    // Declared BEFORE `_user_lease` (and explicitly terminated in `Drop`) so
    // the child process is ALWAYS killed synchronously before the OS-user
    // lease is released.
    session: Arc<AntigravityWireSession>,
    _user_lease: AntigravityUserLeaseGuard,
    ui_session: AiAntigravityUiSessionObserver,
    owner_fingerprint: [u8; 32],
    active: AtomicBool,
    interrupted: AtomicBool,
    interrupt_wake: Notify,
}

impl Drop for ActiveRunEntry {
    fn drop(&mut self) {
        self.session.terminate_sync();
    }
}

impl ActiveRunEntry {
    fn mark_interrupted(&self) {
        self.interrupted.store(true, Ordering::SeqCst);
        self.interrupt_wake.notify_waiters();
    }

    fn is_terminated(&self) -> bool {
        self.interrupted.load(Ordering::SeqCst)
            || !self.ui_session.is_active()
            || self.session.is_killed()
    }
}

struct PendingLaunch {
    owner_fingerprint: [u8; 32],
    cancelled: AtomicBool,
    wake: Notify,
}

enum Slot {
    Launching(Arc<PendingLaunch>),
    Installed(Arc<ActiveRunEntry>),
}

struct ConsumedRunLedgerState {
    /// Run keys that have started or completed prompt dispatch in this process.
    /// Entries are never silently evicted or wall-clock expired.
    consumed: BTreeSet<RunKey>,
    /// Run keys currently reserved for an active/launching dispatch in this
    /// process. Counted toward `max_entries` so committing a reserved run key
    /// into `consumed` is atomic, infallible, and never evicts another entry.
    reserved: BTreeSet<RunKey>,
    max_entries: usize,
}

/// Process-wide, fail-closed, bounded single-prompt ledger shared across all
/// [`AiAntigravityAcpProvider`] and [`AiAntigravityInteractiveGrantService`]
/// instances in the process.
///
/// Lock-ordering invariant: this ledger is a leaf lock (it never acquires
/// `RunTable` or `AiAntigravityInteractiveGrantService` locks).
pub(super) struct ConsumedRunLedger {
    state: SyncMutex<ConsumedRunLedgerState>,
}

impl ConsumedRunLedger {
    pub(super) fn new(max_entries: usize) -> Self {
        Self {
            state: SyncMutex::new(ConsumedRunLedgerState {
                consumed: BTreeSet::new(),
                reserved: BTreeSet::new(),
                max_entries,
            }),
        }
    }

    fn is_consumed_or_reserved(&self, run_key: &RunKey) -> Result<bool, ProviderError> {
        let state = self.state.lock().map_err(|_| ProviderError::Rejected)?;
        Ok(state.consumed.contains(run_key) || state.reserved.contains(run_key))
    }

    fn check_admission(&self, run_key: &RunKey) -> Result<(), ProviderError> {
        let state = self.state.lock().map_err(|_| ProviderError::Rejected)?;
        if state.consumed.contains(run_key) || state.reserved.contains(run_key) {
            return Err(ProviderError::Rejected);
        }
        if state.consumed.len().saturating_add(state.reserved.len()) >= state.max_entries {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    fn try_reserve(&self, run_key: RunKey) -> Result<(), ProviderError> {
        let mut state = self.state.lock().map_err(|_| ProviderError::Rejected)?;
        if state.consumed.contains(&run_key) || state.reserved.contains(&run_key) {
            return Err(ProviderError::Rejected);
        }
        if state.consumed.len().saturating_add(state.reserved.len()) >= state.max_entries {
            return Err(ProviderError::Rejected);
        }
        state.reserved.insert(run_key);
        Ok(())
    }

    fn release_reservation(&self, run_key: &RunKey) {
        if let Ok(mut state) = self.state.lock() {
            state.reserved.remove(run_key);
        }
    }

    fn commit_consumed(&self, run_key: RunKey) {
        if let Ok(mut state) = self.state.lock() {
            let was_reserved = state.reserved.remove(&run_key);
            if state.consumed.contains(&run_key) {
                return;
            }
            if was_reserved
                || state.consumed.len().saturating_add(state.reserved.len()) < state.max_entries
            {
                state.consumed.insert(run_key);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn counts(&self) -> (usize, usize) {
        let state = self.state.lock().expect("ledger lock");
        (state.consumed.len(), state.reserved.len())
    }
}

static PROCESS_CONSUMED_RUN_LEDGER: OnceLock<Arc<ConsumedRunLedger>> = OnceLock::new();

fn process_consumed_run_ledger() -> Arc<ConsumedRunLedger> {
    PROCESS_CONSUMED_RUN_LEDGER
        .get_or_init(|| Arc::new(ConsumedRunLedger::new(MAX_CONSUMED_RUN_ENTRIES)))
        .clone()
}

#[derive(Default)]
struct RunTable {
    active: BTreeMap<RunKey, Slot>,
}

fn remove_exact_entry(
    table: &SyncMutex<RunTable>,
    ledger: &ConsumedRunLedger,
    run_key: &RunKey,
    entry: &Arc<ActiveRunEntry>,
    record_consumed: bool,
) {
    if let Ok(mut guard) = table.lock() {
        let removed_ours = matches!(
            guard.active.get(run_key),
            Some(Slot::Installed(existing)) if Arc::ptr_eq(existing, entry)
        );
        if removed_ours {
            if record_consumed {
                ledger.commit_consumed(*run_key);
            } else {
                ledger.release_reservation(run_key);
            }
            guard.active.remove(run_key);
        } else if record_consumed {
            ledger.commit_consumed(*run_key);
        }
    } else if record_consumed {
        ledger.commit_consumed(*run_key);
    }
}

struct TurnGuard {
    table: Arc<SyncMutex<RunTable>>,
    ledger: Arc<ConsumedRunLedger>,
    run_key: RunKey,
    entry: Arc<ActiveRunEntry>,
    complete: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.entry.active.store(false, Ordering::Release);
        if !self.complete {
            self.entry.mark_interrupted();
        }
        // Run-scoped single-prompt lifecycle: ALWAYS synchronously terminate
        // the child process BEFORE removing the active entry or releasing the
        // exclusive OS-user lease (even when no Tokio runtime is present), and
        // record the run key as consumed atomically with slot removal in the
        // process-wide ledger so a second prompt on the same run is rejected
        // even after EOF/drop or provider replacement.
        let record_consumed = self.complete || self.entry.session.dispatch_started();
        self.entry.session.terminate_sync();
        remove_exact_entry(
            &self.table,
            &self.ledger,
            &self.run_key,
            &self.entry,
            record_consumed,
        );
    }
}

struct PendingSlotGuard {
    table: Arc<SyncMutex<RunTable>>,
    ledger: Arc<ConsumedRunLedger>,
    run_key: RunKey,
    pending: Arc<PendingLaunch>,
    armed: bool,
}

impl Drop for PendingSlotGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut table) = self.table.lock()
            && let Some(Slot::Launching(existing)) = table.active.get(&self.run_key)
            && Arc::ptr_eq(existing, &self.pending)
        {
            table.active.remove(&self.run_key);
            self.ledger.release_reservation(&self.run_key);
        }
    }
}

/// Interactive human-only, single-instance Antigravity ACP provider
/// (`local_harness:acp:antigravity`).
///
/// Enforces:
/// - Closed official binary release allowlist (empty in Slice A so production
///   launch fails closed with [`crate::AiProviderLaunchRefusal::VersionUnsupported`]).
/// - Single foreground owner and single active process guarded by a
///   nonblocking exclusive lease keyed to the dedicated OS user across
///   runtimes/processes (cross-process exclusion requires all host processes
///   for an isolated OS user to share the same canonical `os_lock_dir` and
///   inode namespace).
/// - Atomic consumption of a short-lived one-use host interactive authorization
///   grant at final dispatch (even on direct [`AiProvider`] calls).
/// - Single prompt per run enforced via a process-wide consumed-run ledger
///   shared across all [`AiAntigravityAcpProvider`] and
///   [`AiAntigravityInteractiveGrantService`] instances in the process
///   (covering active turns, completed runs after EOF/drop, and provider
///   replacement). Recorded bindings do not wall-clock expire while
///   in-process, and if the bounded ledger (`4,096` distinct bindings) reaches
///   capacity, further dispatches fail closed with [`ProviderError::Rejected`]
///   rather than evicting an existing key. Across full OS process restarts,
///   durable run-claim ownership and monotonic lease-generation advancement in
///   [`crate::OrmAiRunService`] prevent reusing an old claim.
/// - `BrokerOnly` Fixed Broker isolation, fenced resolved writes,
///   authoritative once-only usage emission, and immediate
///   revocation/termination on UI disconnect, host UI handle drop, or
///   cancellation.
pub struct AiAntigravityAcpProvider {
    registration: Arc<AiAntigravityAcpRegistration>,
    authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
    launcher: Arc<dyn AntigravityLauncher>,
    table: Arc<SyncMutex<RunTable>>,
    ledger: Arc<ConsumedRunLedger>,
    turn_timeout: Duration,
    startup_timeout: Duration,
    cancel_timeout: Duration,
}

impl std::fmt::Debug for AiAntigravityAcpProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityAcpProvider")
            .field("registration", &self.registration)
            .field("admitted", &self.is_admitted())
            .finish_non_exhaustive()
    }
}

impl AiAntigravityAcpProvider {
    /// Constructs a single-instance interactive Antigravity ACP provider backed
    /// by the private concrete official-binary production launcher.
    ///
    /// No unrestricted process factory or transport injection is accepted.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when `turn_timeout` is zero or
    /// exceeds one hour.
    pub fn new(
        registration: Arc<AiAntigravityAcpRegistration>,
        interactive_authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
        turn_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::with_launcher(
            registration,
            interactive_authorizer,
            Arc::new(AntigravityProductionLauncher),
            turn_timeout,
        )
    }

    pub(in crate::providers) fn with_launcher(
        registration: Arc<AiAntigravityAcpRegistration>,
        interactive_authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
        launcher: Arc<dyn AntigravityLauncher>,
        turn_timeout: Duration,
    ) -> Result<Self, ProviderError> {
        Self::with_launcher_and_ledger(
            registration,
            interactive_authorizer,
            launcher,
            turn_timeout,
            process_consumed_run_ledger(),
        )
    }

    fn with_launcher_and_ledger(
        registration: Arc<AiAntigravityAcpRegistration>,
        interactive_authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
        launcher: Arc<dyn AntigravityLauncher>,
        turn_timeout: Duration,
        ledger: Arc<ConsumedRunLedger>,
    ) -> Result<Self, ProviderError> {
        if turn_timeout.is_zero() || turn_timeout > Duration::from_secs(3600) {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(Self {
            registration,
            authorizer: interactive_authorizer,
            launcher,
            table: Arc::new(SyncMutex::new(RunTable::default())),
            ledger,
            turn_timeout,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            cancel_timeout: DEFAULT_CANCEL_TIMEOUT,
        })
    }

    #[cfg(test)]
    pub(super) fn with_launcher_and_ledger_for_test(
        registration: Arc<AiAntigravityAcpRegistration>,
        interactive_authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
        launcher: Arc<dyn AntigravityLauncher>,
        turn_timeout: Duration,
        ledger: Arc<ConsumedRunLedger>,
    ) -> Result<Self, ProviderError> {
        Self::with_launcher_and_ledger(
            registration,
            interactive_authorizer,
            launcher,
            turn_timeout,
            ledger,
        )
    }

    /// Frozen immutable registration owned by this provider.
    #[must_use]
    pub fn registration(&self) -> &AiAntigravityAcpRegistration {
        &self.registration
    }

    /// Whether the configured official release is present in the reviewed
    /// allowlist for the current platform. Always `false` in production Slice A.
    #[must_use]
    pub fn is_admitted(&self) -> bool {
        self.launcher
            .check_release_admission(&self.registration)
            .is_ok()
    }

    fn validate_context(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<
        (
            AiProviderRunBinding,
            AiScope,
            super::registration::AiAntigravityAcpReleaseManifestEntry,
        ),
        ProviderError,
    > {
        // Validate release admission BEFORE any capacity or lease reservation.
        let manifest = self.launcher.check_release_admission(&self.registration)?;

        // Slice A is strictly run-scoped interactive-only: refuse retained
        // sessions, background compaction, and raw/unmanaged requests.
        if context.provider_session().is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.registration.validate_request(request)?;
        context.validate_request(&ProviderKind::LocalHarness, request)?;
        context.validate_provider_profile(
            &ProviderKind::LocalHarness,
            request,
            AI_ANTIGRAVITY_ACP_PROFILE_ID,
        )?;
        let scope = context
            .model_inference_scope()
            .ok_or(ProviderError::EgressDenied)?
            .clone();
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        Ok((binding, scope, manifest))
    }

    async fn dispatch_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> AiProviderDispatchOutcome {
        let (request, references) = dispatch.into_unavailable_parts();
        let (binding, scope, manifest) = match self.validate_context(&request, &context) {
            Ok(valid) => valid,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };
        let Some(responder) = responder else {
            // Fixed Broker dynamic tool responder is mandatory for BrokerOnly.
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Unsupported);
        };
        if let Err(error) = context.authorize_tool_source_delivery().await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        // Compute canonical input digest and atomically consume the one-use
        // human interactive grant at final dispatch (zero bypass even on
        // direct AiProvider calls).
        let input_digest = match self.registration.canonical_input_digest(&request) {
            Ok(digest) => digest,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };
        let grant_request = AiAntigravityInteractiveGrantRequest {
            binding,
            scope,
            session_id: context.session_id(),
            adapter_id: self.adapter_id(),
            input_digest,
        };
        let ui_session = match self
            .authorizer
            .consume_interactive_grant(&grant_request)
            .await
        {
            Ok(handle) => handle,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };
        if !ui_session.is_active() {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Cancelled);
        }

        // Build profile, Fixed Broker codec, and usage tracker BEFORE launching
        // so post-launch attachment is infallible and cannot leak a live child.
        let prepared =
            match PreparedAntigravitySession::prepare(self.registration.clone(), &manifest) {
                Ok(prepared) => prepared,
                Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
            };

        let run_key = RunKey::from_binding(&binding);

        // Single foreground owner and single active process per provider AND
        // per dedicated OS user lease across runtimes/processes. Also enforce
        // single-prompt-per-run across already-completed/dispatched runs via
        // the process-wide fail-closed consumed-run ledger.
        let (pending, mut pending_guard) = {
            let mut table = match self.table.lock() {
                Ok(table) => table,
                Err(_) => {
                    return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                        ProviderError::Rejected,
                    );
                }
            };
            if self
                .ledger
                .is_consumed_or_reserved(&run_key)
                .unwrap_or(true)
            {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Rejected);
            }
            if let Some(existing) = table.active.get(&run_key) {
                match existing {
                    Slot::Launching(_) => {
                        return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                            ProviderError::Rejected,
                        );
                    }
                    Slot::Installed(entry) => {
                        // Second prompt on the same run or non-owner is always refused.
                        let _ = entry.owner_fingerprint;
                        return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                            ProviderError::Rejected,
                        );
                    }
                }
            }
            if !table.active.is_empty() {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                    ProviderError::RateLimited,
                );
            }
            if let Err(error) = self.ledger.try_reserve(run_key) {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
            }
            let pending = Arc::new(PendingLaunch {
                owner_fingerprint: binding.owner_fingerprint(),
                cancelled: AtomicBool::new(false),
                wake: Notify::new(),
            });
            table
                .active
                .insert(run_key, Slot::Launching(pending.clone()));
            let guard = PendingSlotGuard {
                table: self.table.clone(),
                ledger: self.ledger.clone(),
                run_key,
                pending: pending.clone(),
                armed: true,
            };
            (pending, guard)
        };

        let user_lease = match AntigravityUserLeaseGuard::try_acquire(
            self.registration.isolated_os_user(),
            self.registration.os_lock_path(),
        ) {
            Ok(lease) => lease,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };

        let usage_channel = context.usage_details_channel();
        let delivery = self.registration.resolved_entity_reference_delivery();
        let input = AntigravityPromptInput::from_parts(request, &references, delivery);
        drop(references);

        // Arm waiters BEFORE checking liveness so a concurrent disconnect or
        // interrupt between the check and `select!` cannot be lost.
        let launched = {
            let mut pending_wake = std::pin::pin!(pending.wake.notified());
            pending_wake.as_mut().enable();
            let mut disconnect_wake = std::pin::pin!(ui_session.disconnect_notified());
            disconnect_wake.as_mut().enable();

            if !ui_session.is_active() || pending.cancelled.load(Ordering::SeqCst) {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Cancelled);
            }
            if let Err(error) = self.launcher.check_release_admission(&self.registration) {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
            }

            tokio::select! {
                biased;
                () = &mut pending_wake => Err(ProviderError::Cancelled),
                () = &mut disconnect_wake => Err(ProviderError::Cancelled),
                result = tokio::time::timeout(
                    self.startup_timeout,
                    self.launcher.launch(&self.registration, &manifest),
                ) => result
                    .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                    .and_then(|r| r),
            }
        };
        let launched = match launched {
            Ok(proc) => proc,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };

        let wire_session = Arc::new(prepared.attach(launched));
        ui_session.bind_kill_handle(&wire_session.kill_handle());

        let entry = Arc::new(ActiveRunEntry {
            session: wire_session.clone(),
            _user_lease: user_lease,
            ui_session: ui_session.clone(),
            owner_fingerprint: binding.owner_fingerprint(),
            active: AtomicBool::new(true),
            interrupted: AtomicBool::new(false),
            interrupt_wake: Notify::new(),
        });

        // Transition Launching -> Installed atomically (never holding the sync
        // mutex guard across an `.await`).
        let install_result: Result<(), ProviderError> = {
            match self.table.lock() {
                Ok(mut table) => {
                    let still_ours = matches!(
                        table.active.get(&run_key),
                        Some(Slot::Launching(existing)) if Arc::ptr_eq(existing, &pending)
                    );
                    if pending.cancelled.load(Ordering::SeqCst)
                        || !ui_session.is_active()
                        || !still_ours
                    {
                        Err(ProviderError::Cancelled)
                    } else {
                        pending_guard.armed = false;
                        table.active.insert(run_key, Slot::Installed(entry.clone()));
                        Ok(())
                    }
                }
                Err(_) => Err(ProviderError::Rejected),
            }
        };
        if let Err(error) = install_result {
            wire_session.cancel_and_reap(self.cancel_timeout).await;
            drop(entry);
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        let guard = TurnGuard {
            table: self.table.clone(),
            ledger: self.ledger.clone(),
            run_key,
            entry: entry.clone(),
            complete: false,
        };

        // Pre-dispatch handshake: initialize + oauth-personal + session/new.
        // Zero user prompt content has been disclosed yet.
        let init_outcome = {
            let mut interrupt_wake = std::pin::pin!(entry.interrupt_wake.notified());
            interrupt_wake.as_mut().enable();
            let mut disconnect_wake = std::pin::pin!(ui_session.disconnect_notified());
            disconnect_wake.as_mut().enable();

            if entry.is_terminated() {
                Err(ProviderError::Cancelled)
            } else {
                tokio::select! {
                    biased;
                    () = &mut interrupt_wake => Err(ProviderError::Cancelled),
                    () = &mut disconnect_wake => Err(ProviderError::Cancelled),
                    result = tokio::time::timeout(
                        self.startup_timeout,
                        wire_session.initialize_and_open_session(),
                    ) => result
                        .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                        .and_then(|r| r),
                }
            }
        };
        if let Err(error) = init_outcome {
            wire_session.cancel_and_reap(self.cancel_timeout).await;
            drop(guard);
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        // Recheck release admission, UI liveness, and cancellation immediately
        // before sending prompt, arming waiters BEFORE checking liveness.
        let deadline = tokio::time::Instant::now() + self.turn_timeout;
        let prompt_result = {
            let mut interrupt_wake = std::pin::pin!(entry.interrupt_wake.notified());
            interrupt_wake.as_mut().enable();
            let mut disconnect_wake = std::pin::pin!(ui_session.disconnect_notified());
            disconnect_wake.as_mut().enable();

            if entry.is_terminated() {
                Err(ProviderError::Cancelled)
            } else if let Err(error) = self.launcher.check_release_admission(&self.registration) {
                Err(error)
            } else {
                tokio::select! {
                    biased;
                    () = &mut interrupt_wake => Err(ProviderError::Cancelled),
                    () = &mut disconnect_wake => Err(ProviderError::Cancelled),
                    result = tokio::time::timeout_at(
                        deadline,
                        wire_session.send_single_prompt(input, responder),
                    ) => result
                        .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                        .and_then(|r| r),
                }
            }
        };

        let mut stream = match prompt_result {
            Ok(stream) => stream,
            Err(error) => {
                let dispatched = wire_session.dispatch_started();
                wire_session.cancel_and_reap(self.cancel_timeout).await;
                drop(guard);
                return if dispatched {
                    AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error)
                } else {
                    AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
                };
            }
        };

        let provider_instance_id = self.registration.provider_instance_id().cloned();
        let cancel_timeout = self.cancel_timeout;

        let validated: ProviderEventStream = Box::pin(async_stream::try_stream! {
            let mut guard = guard;
            let mut started = false;
            let mut usage_seen = false;
            let mut completed = false;
            let mut text_bytes = 0_usize;

            loop {
                let next_item = {
                    let mut interrupt_wake = std::pin::pin!(guard.entry.interrupt_wake.notified());
                    interrupt_wake.as_mut().enable();
                    let mut disconnect_wake =
                        std::pin::pin!(guard.entry.ui_session.disconnect_notified());
                    disconnect_wake.as_mut().enable();

                    if guard.entry.is_terminated() {
                        Err(ProviderError::Cancelled)
                    } else {
                        tokio::select! {
                            biased;
                            () = &mut interrupt_wake => Err(ProviderError::Cancelled),
                            () = &mut disconnect_wake => Err(ProviderError::Cancelled),
                            item = tokio::time::timeout_at(deadline, stream.next()) => {
                                item.map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                            }
                        }
                    }
                };
                let next_item = match next_item {
                    Ok(item) => item,
                    Err(error) => {
                        wire_session.cancel_and_reap(cancel_timeout).await;
                        Err(error)?;
                        unreachable!();
                    }
                };
                let Some(item) = next_item else {
                    break;
                };
                let event = match item {
                    Ok(ev) => ev,
                    Err(error) => {
                        wire_session.cancel_and_reap(cancel_timeout).await;
                        Err(error)?;
                        unreachable!();
                    }
                };
                if guard.entry.is_terminated() {
                    wire_session.cancel_and_reap(cancel_timeout).await;
                    Err(ProviderError::Cancelled)?;
                }
                if completed {
                    wire_session.cancel_and_reap(cancel_timeout).await;
                    Err(ProviderError::Rejected)?;
                }
                match &event {
                    ProviderEvent::ResponseStarted { .. } if !started => started = true,
                    ProviderEvent::TextDelta { text } if started && !usage_seen => {
                        text_bytes = text_bytes
                            .checked_add(text.len())
                            .ok_or(ProviderError::Rejected)?;
                        if text_bytes > 16 * 1024 * 1024 {
                            wire_session.cancel_and_reap(cancel_timeout).await;
                            Err(ProviderError::Classified(crate::AiProviderFailureCategory::ProtocolFrameLimit))?;
                        }
                    }
                    ProviderEvent::ToolCallStarted { .. }
                    | ProviderEvent::ToolCallCompleted { .. }
                        if started && !usage_seen => {}
                    ProviderEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                    } if started && !usage_seen => {
                        let Some(wire_usage) = wire_session.take_final_usage() else {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::UsageIncomplete,
                            ))?;
                            unreachable!();
                        };
                        if wire_usage.input_tokens != *input_tokens
                            || wire_usage.output_tokens != *output_tokens
                            || wire_usage.cached_input_tokens != *cached_input_tokens
                        {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::UsageInvalid,
                            ))?;
                        }
                        if let Some(channel) = &usage_channel {
                            let mut details = AiUsageRecordingDetails::new()
                                .with_cache_write_input_tokens(wire_usage.cache_write_input_tokens)
                                .with_reasoning_output_tokens(wire_usage.reasoning_output_tokens)
                                .with_harness_kind(AiHarnessDriverKind::antigravity());
                            if let Some(instance_id) = &provider_instance_id {
                                details = details.with_provider_instance_id(instance_id.clone());
                            }
                            channel.record(details)?;
                        }
                        usage_seen = true;
                    }
                    ProviderEvent::ResponseCompleted { .. } if usage_seen => completed = true,
                    _ => {
                        wire_session.cancel_and_reap(cancel_timeout).await;
                        Err(ProviderError::Rejected)?;
                    }
                }
                yield event;
            }
            if !completed {
                wire_session.cancel_and_reap(cancel_timeout).await;
                Err(ProviderError::Classified(
                    crate::AiProviderFailureCategory::UsageIncomplete,
                ))?;
            }
            guard.complete = true;
        });

        AiProviderDispatchOutcome::Dispatched(validated)
    }
}

#[async_trait]
impl AiProvider for AiAntigravityAcpProvider {
    fn adapter_id(&self) -> ProviderAdapterId {
        ProviderAdapterId::for_registered_profile(
            ProviderKind::LocalHarness,
            AI_ANTIGRAVITY_ACP_PROFILE_ID,
        )
    }

    fn capabilities(&self) -> ProviderCapabilities {
        if !self.is_admitted() {
            return ProviderCapabilities::default();
        }
        ProviderCapabilities {
            capability_delivery_modes: [AiCapabilityDeliveryMode::FixedBroker]
                .into_iter()
                .collect(),
            streaming: true,
            custom_tools: true,
            parallel_tool_calls: false,
            provider_retained_continuation: false,
            stateless_continuation: false,
            local: true,
            maximum_context_tokens: None,
            maximum_output_tokens: Some(self.registration.maximum_output_tokens()),
            ..Default::default()
        }
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        let (binding, _, _) = self.validate_context(request, context)?;
        let run_key = RunKey::from_binding(&binding);
        let table = self.table.lock().map_err(|_| ProviderError::Rejected)?;
        if table.active.contains_key(&run_key) {
            return Err(ProviderError::Rejected);
        }
        self.ledger.check_admission(&run_key)?;
        Ok(())
    }

    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        // Generic completion without Fixed Broker responder is refused.
        self.dispatch_turn(request, context, None).await
    }

    async fn stream(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self.dispatch(request, context).await {
            AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        self.dispatch_turn(request, context, Some(responder)).await
    }

    async fn stream_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_with_dynamic_tools(request, context, responder)
            .await
        {
            AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        let run_key = RunKey::from_binding(binding);
        let entry = {
            let table = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match table.active.get(&run_key) {
                Some(Slot::Launching(pending)) => {
                    if pending.owner_fingerprint != binding.owner_fingerprint() {
                        return Err(ProviderError::Rejected);
                    }
                    pending.cancelled.store(true, Ordering::SeqCst);
                    pending.wake.notify_waiters();
                    return Ok(AiProviderRunInterruptOutcome::Requested);
                }
                Some(Slot::Installed(entry)) => {
                    if entry.owner_fingerprint != binding.owner_fingerprint() {
                        return Err(ProviderError::Rejected);
                    }
                    entry.mark_interrupted();
                    entry.clone()
                }
                None => return Ok(AiProviderRunInterruptOutcome::NotActive),
            }
        };
        entry.session.cancel_and_reap(self.cancel_timeout).await;
        remove_exact_entry(
            &self.table,
            &self.ledger,
            &run_key,
            &entry,
            entry.session.dispatch_started(),
        );
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        _reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        let run_key = RunKey::from_binding(binding);
        let entry = {
            let table = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match table.active.get(&run_key) {
                Some(Slot::Launching(pending)) => {
                    if pending.owner_fingerprint != binding.owner_fingerprint() {
                        return Err(ProviderError::Rejected);
                    }
                    pending.cancelled.store(true, Ordering::SeqCst);
                    pending.wake.notify_waiters();
                    return Ok(AiProviderRunCloseOutcome::Closed);
                }
                Some(Slot::Installed(entry)) => {
                    if entry.owner_fingerprint != binding.owner_fingerprint() {
                        return Err(ProviderError::Rejected);
                    }
                    entry.mark_interrupted();
                    entry.clone()
                }
                None => return Ok(AiProviderRunCloseOutcome::NotActive),
            }
        };
        entry.session.cancel_and_reap(self.cancel_timeout).await;
        remove_exact_entry(
            &self.table,
            &self.ledger,
            &run_key,
            &entry,
            entry.session.dispatch_started(),
        );
        Ok(AiProviderRunCloseOutcome::Closed)
    }
}

#[cfg(all(
    test,
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp",
    feature = "sqlite"
))]
pub(crate) mod tests_support {
    use super::*;
    use crate::providers::antigravity_acp::launch::{
        AiAntigravityAcpPlatform, LaunchedAntigravityProcess,
    };
    use crate::providers::antigravity_acp::registration::AiAntigravityAcpReleaseManifestEntry;

    struct CoexistenceSyntheticLauncher {
        manifest: AiAntigravityAcpReleaseManifestEntry,
    }

    #[async_trait]
    impl AntigravityLauncher for CoexistenceSyntheticLauncher {
        fn check_release_admission(
            &self,
            registration: &AiAntigravityAcpRegistration,
        ) -> Result<AiAntigravityAcpReleaseManifestEntry, ProviderError> {
            registration
                .match_reviewed_release(std::slice::from_ref(&self.manifest))
                .copied()
                .ok_or(ProviderError::LaunchRefused(
                    crate::AiProviderLaunchRefusal::VersionUnsupported,
                ))
        }

        async fn launch(
            &self,
            _registration: &AiAntigravityAcpRegistration,
            _manifest: &AiAntigravityAcpReleaseManifestEntry,
        ) -> Result<LaunchedAntigravityProcess, ProviderError> {
            Err(ProviderError::Unavailable)
        }
    }

    pub(crate) fn new_admitted_antigravity_provider_for_coexistence_test(
        os_user: &str,
    ) -> AiAntigravityAcpProvider {
        let platform =
            AiAntigravityAcpPlatform::current().unwrap_or(AiAntigravityAcpPlatform::LinuxX86_64);
        let manifest = AiAntigravityAcpReleaseManifestEntry {
            provenance: "synthetic-test-fixture",
            platform,
            executable_name: "antigravity-acp",
            version: "1.0.0",
            executable_sha256: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            exact_version_output: "antigravity-acp 1.0.0",
            fixed_argv: &["--stdio"],
            acp_protocol_version: 1,
        };
        let registration = AiAntigravityAcpRegistration::new(
            platform,
            std::path::PathBuf::from("/opt/antigravity/bin/antigravity-acp"),
            manifest.executable_sha256.to_owned(),
            manifest.version.to_owned(),
            manifest.exact_version_output.to_owned(),
            vec!["--stdio".to_owned()],
            os_user.to_owned(),
            std::path::PathBuf::from("/opt/antigravity/locks"),
            std::path::PathBuf::from("/opt/antigravity/empty-cwd"),
            "gemini-2.5-pro".to_owned(),
            "Use only the three canonical Fixed Broker tools.".to_owned(),
            AiAntigravityAcpRegistration::canonical_fixed_broker_definitions(),
            16_384,
            4_096,
            8,
            16,
        )
        .expect("synthetic antigravity registration should validate");
        AiAntigravityAcpProvider::with_launcher(
            Arc::new(registration),
            Arc::new(AiAntigravityInteractiveGrantService::new()),
            Arc::new(CoexistenceSyntheticLauncher { manifest }),
            Duration::from_secs(5),
        )
        .expect("synthetic antigravity provider should construct")
    }
}
