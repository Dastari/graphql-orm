//! Interactive human-only authorization grants, single-instance OS-user
//! admission, and `AiProvider` implementation for Antigravity ACP.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex, Weak};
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

/// Active interactive human UI session handle.
///
/// Disconnecting or dropping this handle immediately revokes all interactive
/// authorization grants bound to the UI session and wakes any active
/// Antigravity ACP run so its process group is terminated without delay.
#[derive(Clone)]
pub struct AiAntigravityUiSessionHandle {
    active: Arc<AtomicBool>,
    disconnect_wake: Arc<Notify>,
    bound_terminators: Arc<SyncMutex<Vec<Weak<dyn AntigravityKillHandle>>>>,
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
            active: Arc::new(AtomicBool::new(true)),
            disconnect_wake: Arc::new(Notify::new()),
            bound_terminators: Arc::new(SyncMutex::new(Vec::new())),
        }
    }

    /// Returns whether the foreground human UI session is still connected.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    /// Revokes interactive authority for this UI session, notifies all
    /// listeners immediately, and synchronously terminates any bound active
    /// Antigravity ACP child process.
    pub fn disconnect(&self) {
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

    pub(crate) fn bind_kill_handle(&self, kill: &Arc<dyn AntigravityKillHandle>) {
        if let Ok(mut list) = self.bound_terminators.lock() {
            list.retain(|weak| weak.strong_count() > 0);
            list.push(Arc::downgrade(kill));
        }
        if !self.is_active() && !kill.is_killed() {
            kill.terminate();
        }
    }

    pub(crate) fn disconnect_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.disconnect_wake.notified()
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
}

/// Short-lived, one-use interactive human authorization grant bound to one
/// authenticated human principal (`UserSession`), [`AiScope`], session, run,
/// attempt, lease generation, adapter, canonical input digest, and live
/// foreground UI session.
///
/// Hosts pre-issue this grant before dispatch using public inputs
/// ([`Self::new`] or [`Self::for_run_lease`]) and register it in
/// [`AiAntigravityInteractiveGrantService`].
#[derive(Clone)]
pub struct AiAntigravityInteractiveGrant {
    key: GrantKey,
    scope: AiScope,
    adapter_id: ProviderAdapterId,
    input_digest: String,
    ui_session: AiAntigravityUiSessionHandle,
    expires_at: Instant,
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
        ui_session: AiAntigravityUiSessionHandle,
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
            ui_session,
            expires_at: Instant::now() + ttl,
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
        ui_session: AiAntigravityUiSessionHandle,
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

    /// Foreground UI session handle bound to this grant.
    #[must_use]
    pub fn ui_session(&self) -> &AiAntigravityUiSessionHandle {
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
    /// matching `request`, returning the bound [`AiAntigravityUiSessionHandle`]
    /// so UI disconnection immediately revokes the running process.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] for missing, mismatched, expired, or
    /// already-consumed grants, or [`ProviderError::Cancelled`] when the bound
    /// UI session has disconnected.
    async fn consume_interactive_grant(
        &self,
        request: &AiAntigravityInteractiveGrantRequest,
    ) -> Result<AiAntigravityUiSessionHandle, ProviderError>;
}

/// Built-in host-owned one-use interactive grant registry implementing
/// [`AiAntigravityInteractiveAuthorizer`].
#[derive(Default)]
pub struct AiAntigravityInteractiveGrantService {
    grants: SyncMutex<BTreeMap<GrantKey, AiAntigravityInteractiveGrant>>,
}

impl std::fmt::Debug for AiAntigravityInteractiveGrantService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiAntigravityInteractiveGrantService")
            .finish_non_exhaustive()
    }
}

impl AiAntigravityInteractiveGrantService {
    /// Creates an empty interactive grant service.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one short-lived single-use grant for a foreground human prompt.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::Rejected`] if a grant for the same run binding
    /// already exists, the grant is already expired, or the bound UI session
    /// is already disconnected.
    pub fn issue_grant(&self, grant: AiAntigravityInteractiveGrant) -> Result<(), ProviderError> {
        if !grant.ui_session.is_active() || Instant::now() >= grant.expires_at {
            return Err(ProviderError::Rejected);
        }
        let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
        // Prune expired or disconnected entries opportunistically.
        let now = Instant::now();
        guard.retain(|_, existing| existing.expires_at > now && existing.ui_session.is_active());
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
    ) -> Result<AiAntigravityUiSessionHandle, ProviderError> {
        let lookup_key = GrantKey::from_binding(request.binding);
        let grant = {
            let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
            guard.remove(&lookup_key)
        }
        .ok_or(ProviderError::Rejected)?;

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
    ui_session: AiAntigravityUiSessionHandle,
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

type ActiveTable = BTreeMap<RunKey, Slot>;

fn remove_exact_entry(
    table: &SyncMutex<ActiveTable>,
    run_key: &RunKey,
    entry: &Arc<ActiveRunEntry>,
) {
    if let Ok(mut map) = table.lock()
        && let Some(Slot::Installed(existing)) = map.get(run_key)
        && Arc::ptr_eq(existing, entry)
    {
        map.remove(run_key);
    }
}

struct TurnGuard {
    table: Arc<SyncMutex<ActiveTable>>,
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
        // exclusive OS-user lease (even when no Tokio runtime is present).
        self.entry.session.terminate_sync();
        remove_exact_entry(&self.table, &self.run_key, &self.entry);
    }
}

struct PendingSlotGuard {
    table: Arc<SyncMutex<ActiveTable>>,
    run_key: RunKey,
    pending: Arc<PendingLaunch>,
    armed: bool,
}

impl Drop for PendingSlotGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut map) = self.table.lock()
            && let Some(Slot::Launching(existing)) = map.get(&self.run_key)
            && Arc::ptr_eq(existing, &self.pending)
        {
            map.remove(&self.run_key);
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
///   runtimes/processes.
/// - Atomic consumption of a short-lived one-use host interactive authorization
///   grant at final dispatch (even on direct [`AiProvider`] calls).
/// - Single prompt per run, `BrokerOnly` Fixed Broker isolation, fenced
///   resolved writes, authoritative once-only usage emission, and immediate
///   revocation/termination on UI disconnect or cancellation.
pub struct AiAntigravityAcpProvider {
    registration: Arc<AiAntigravityAcpRegistration>,
    authorizer: Arc<dyn AiAntigravityInteractiveAuthorizer>,
    launcher: Arc<dyn AntigravityLauncher>,
    table: Arc<SyncMutex<ActiveTable>>,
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
        if turn_timeout.is_zero() || turn_timeout > Duration::from_secs(3600) {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(Self {
            registration,
            authorizer: interactive_authorizer,
            launcher,
            table: Arc::new(SyncMutex::new(BTreeMap::new())),
            turn_timeout,
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            cancel_timeout: DEFAULT_CANCEL_TIMEOUT,
        })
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
        // per dedicated OS user lease across runtimes/processes.
        let (pending, mut pending_guard) = {
            let mut map = match self.table.lock() {
                Ok(map) => map,
                Err(_) => {
                    return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                        ProviderError::Rejected,
                    );
                }
            };
            if let Some(existing) = map.get(&run_key) {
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
            if !map.is_empty() {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(
                    ProviderError::RateLimited,
                );
            }
            let pending = Arc::new(PendingLaunch {
                owner_fingerprint: binding.owner_fingerprint(),
                cancelled: AtomicBool::new(false),
                wake: Notify::new(),
            });
            map.insert(run_key, Slot::Launching(pending.clone()));
            let guard = PendingSlotGuard {
                table: self.table.clone(),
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
                Ok(mut map) => {
                    let still_ours = matches!(
                        map.get(&run_key),
                        Some(Slot::Launching(existing)) if Arc::ptr_eq(existing, &pending)
                    );
                    if pending.cancelled.load(Ordering::SeqCst)
                        || !ui_session.is_active()
                        || !still_ours
                    {
                        Err(ProviderError::Cancelled)
                    } else {
                        pending_guard.armed = false;
                        map.insert(run_key, Slot::Installed(entry.clone()));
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
        self.validate_context(request, context).map(|_| ())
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
            let map = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match map.get(&run_key) {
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
        remove_exact_entry(&self.table, &run_key, &entry);
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        _reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        let run_key = RunKey::from_binding(binding);
        let entry = {
            let map = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match map.get(&run_key) {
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
        remove_exact_entry(&self.table, &run_key, &entry);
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
