//! Interactive human-only authorization grants, single-instance OS-user
//! admission, and `AiProvider` implementation for Antigravity ACP.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt;
use tokio::sync::Notify;

use super::launch::{
    AntigravityLauncher, AntigravityProductionLauncher, AntigravityUserLeaseGuard,
};
use super::profile::{AntigravityPromptInput, AntigravityWireSession};
use super::registration::{AI_ANTIGRAVITY_ACP_PROFILE_ID, AiAntigravityAcpRegistration};
use crate::{
    AiCapabilityDeliveryMode, AiHarnessDriverKind, AiProvider, AiProviderDispatchOutcome,
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, AiSessionId, AiUsageRecordingDetails, ModelRequest,
    ProviderAdapterId, ProviderCapabilities, ProviderDynamicToolResponder, ProviderError,
    ProviderEvent, ProviderEventStream, ProviderKind, ProviderRequestContext,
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
        }
    }

    /// Returns whether the foreground human UI session is still connected.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    /// Revokes interactive authority for this UI session and notifies all
    /// listeners immediately.
    pub fn disconnect(&self) {
        self.active.store(false, Ordering::Release);
        self.disconnect_wake.notify_waiters();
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

/// Short-lived, one-use interactive human authorization grant bound to one
/// authenticated principal, session, run, adapter, canonical input digest, and
/// live foreground UI session.
#[derive(Clone)]
pub struct AiAntigravityInteractiveGrant {
    binding: AiProviderRunBinding,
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
    /// Constructs a validated short-lived interactive authorization grant.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] when `ttl` is zero or exceeds
    /// 5 minutes, `adapter_id` is not `local_harness:acp:antigravity`,
    /// `input_digest` is not a valid SHA-256 hex digest, or `ui_session` is
    /// already disconnected.
    pub fn new(
        binding: AiProviderRunBinding,
        adapter_id: ProviderAdapterId,
        input_digest: String,
        ui_session: AiAntigravityUiSessionHandle,
        ttl: Duration,
    ) -> Result<Self, ProviderError> {
        if ttl.is_zero()
            || ttl > MAX_INTERACTIVE_GRANT_TTL
            || adapter_id.kind() != &ProviderKind::LocalHarness
            || adapter_id.profile_id() != Some(AI_ANTIGRAVITY_ACP_PROFILE_ID)
            || !crate::valid_sha256(&input_digest)
            || !ui_session.is_active()
        {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(Self {
            binding,
            adapter_id,
            input_digest,
            ui_session,
            expires_at: Instant::now() + ttl,
        })
    }

    /// Run binding this grant authorizes.
    #[must_use]
    pub const fn binding(&self) -> AiProviderRunBinding {
        self.binding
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
    grants: SyncMutex<BTreeMap<AiProviderRunBinding, AiAntigravityInteractiveGrant>>,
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
    /// already exists or the bound UI session is already disconnected.
    pub fn issue_grant(&self, grant: AiAntigravityInteractiveGrant) -> Result<(), ProviderError> {
        if !grant.ui_session.is_active() || Instant::now() >= grant.expires_at {
            return Err(ProviderError::Rejected);
        }
        let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
        // Prune expired or disconnected entries opportunistically.
        let now = Instant::now();
        guard.retain(|_, existing| existing.expires_at > now && existing.ui_session.is_active());
        if guard.contains_key(&grant.binding) {
            return Err(ProviderError::Rejected);
        }
        guard.insert(grant.binding, grant);
        Ok(())
    }
}

#[async_trait]
impl AiAntigravityInteractiveAuthorizer for AiAntigravityInteractiveGrantService {
    async fn consume_interactive_grant(
        &self,
        request: &AiAntigravityInteractiveGrantRequest,
    ) -> Result<AiAntigravityUiSessionHandle, ProviderError> {
        let grant = {
            let mut guard = self.grants.lock().map_err(|_| ProviderError::Rejected)?;
            guard.remove(&request.binding)
        }
        .ok_or(ProviderError::Rejected)?;

        if !grant.ui_session.is_active() {
            return Err(ProviderError::Cancelled);
        }
        if Instant::now() >= grant.expires_at {
            return Err(ProviderError::Rejected);
        }
        if grant.binding != request.binding
            || grant.binding.session_id() != request.session_id
            || grant.adapter_id != request.adapter_id
            || grant.input_digest != request.input_digest
        {
            return Err(ProviderError::Rejected);
        }
        Ok(grant.ui_session)
    }
}

struct ActiveRunEntry {
    _user_lease: AntigravityUserLeaseGuard,
    session: Arc<AntigravityWireSession>,
    ui_session: AiAntigravityUiSessionHandle,
    owner_fingerprint: [u8; 32],
    active: AtomicBool,
    interrupted: AtomicBool,
    interrupt_wake: Notify,
}

impl ActiveRunEntry {
    fn mark_interrupted(&self) {
        self.interrupted.store(true, Ordering::Release);
        self.interrupt_wake.notify_waiters();
    }

    fn is_terminated(&self) -> bool {
        self.interrupted.load(Ordering::Acquire)
            || !self.ui_session.is_active()
            || self.session.is_killed()
    }
}

struct PendingLaunch {
    cancelled: AtomicBool,
    wake: Notify,
}

enum Slot {
    Launching(Arc<PendingLaunch>),
    Installed(Arc<ActiveRunEntry>),
}

type ActiveTable = BTreeMap<AiProviderRunBinding, Slot>;

fn remove_exact_entry(
    table: &SyncMutex<ActiveTable>,
    binding: &AiProviderRunBinding,
    entry: &Arc<ActiveRunEntry>,
) {
    if let Ok(mut map) = table.lock()
        && let Some(Slot::Installed(existing)) = map.get(binding)
        && Arc::ptr_eq(existing, entry)
    {
        map.remove(binding);
    }
}

struct TurnGuard {
    table: Arc<SyncMutex<ActiveTable>>,
    binding: AiProviderRunBinding,
    entry: Arc<ActiveRunEntry>,
    complete: bool,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.entry.active.store(false, Ordering::Release);
        if !self.complete {
            self.entry.mark_interrupted();
        }
        // Run-scoped single-prompt lifecycle: ALWAYS reap the process and
        // release the exclusive OS-user lease when the turn ends or drops.
        let session = self.entry.session.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                session.cancel_and_reap(Duration::from_millis(250)).await;
            });
        }
        remove_exact_entry(&self.table, &self.binding, &self.entry);
    }
}

struct PendingSlotGuard {
    table: Arc<SyncMutex<ActiveTable>>,
    binding: AiProviderRunBinding,
    pending: Arc<PendingLaunch>,
    armed: bool,
}

impl Drop for PendingSlotGuard {
    fn drop(&mut self) {
        if self.armed
            && let Ok(mut map) = self.table.lock()
            && let Some(Slot::Launching(existing)) = map.get(&self.binding)
            && Arc::ptr_eq(existing, &self.pending)
        {
            map.remove(&self.binding);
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
        let binding = context.run_binding().ok_or(ProviderError::Rejected)?;
        Ok((binding, manifest))
    }

    async fn dispatch_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> AiProviderDispatchOutcome {
        let (request, references) = dispatch.into_unavailable_parts();
        let (binding, manifest) = match self.validate_context(&request, &context) {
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
            if let Some(existing) = map.get(&binding) {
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
                cancelled: AtomicBool::new(false),
                wake: Notify::new(),
            });
            map.insert(binding, Slot::Launching(pending.clone()));
            let guard = PendingSlotGuard {
                table: self.table.clone(),
                binding,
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

        // Recheck release admission & UI liveness immediately before spawn.
        if !ui_session.is_active() || pending.cancelled.load(Ordering::Acquire) {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Cancelled);
        }
        if let Err(error) = self.launcher.check_release_admission(&self.registration) {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        let launched = tokio::select! {
            biased;
            () = pending.wake.notified() => Err(ProviderError::Cancelled),
            () = ui_session.disconnect_notified() => Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                self.launcher.launch(&self.registration, &manifest),
            ) => result
                .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                .and_then(|r| r),
        };
        let launched = match launched {
            Ok(proc) => proc,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };

        let wire_session =
            match AntigravityWireSession::new(self.registration.clone(), &manifest, launched) {
                Ok(session) => Arc::new(session),
                Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
            };

        let entry = Arc::new(ActiveRunEntry {
            _user_lease: user_lease,
            session: wire_session.clone(),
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
                        map.get(&binding),
                        Some(Slot::Launching(existing)) if Arc::ptr_eq(existing, &pending)
                    );
                    if pending.cancelled.load(Ordering::Acquire)
                        || !ui_session.is_active()
                        || !still_ours
                    {
                        Err(ProviderError::Cancelled)
                    } else {
                        pending_guard.armed = false;
                        map.insert(binding, Slot::Installed(entry.clone()));
                        Ok(())
                    }
                }
                Err(_) => Err(ProviderError::Rejected),
            }
        };
        if let Err(error) = install_result {
            wire_session.cancel_and_reap(self.cancel_timeout).await;
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        let guard = TurnGuard {
            table: self.table.clone(),
            binding,
            entry: entry.clone(),
            complete: false,
        };

        // Pre-dispatch handshake: initialize + oauth-personal + session/new.
        // Zero user prompt content has been disclosed yet.
        let init_outcome = tokio::select! {
            biased;
            () = entry.interrupt_wake.notified() => Err(ProviderError::Cancelled),
            () = ui_session.disconnect_notified() => Err(ProviderError::Cancelled),
            result = tokio::time::timeout(
                self.startup_timeout,
                wire_session.initialize_and_open_session(),
            ) => result
                .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                .and_then(|r| r),
        };
        if let Err(error) = init_outcome {
            wire_session.cancel_and_reap(self.cancel_timeout).await;
            drop(guard);
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }

        // Recheck UI liveness & cancellation immediately before sending prompt.
        if entry.is_terminated() {
            wire_session.cancel_and_reap(self.cancel_timeout).await;
            drop(guard);
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Cancelled);
        }

        let deadline = tokio::time::Instant::now() + self.turn_timeout;
        let prompt_result = tokio::select! {
            biased;
            () = entry.interrupt_wake.notified() => Err(ProviderError::Cancelled),
            () = ui_session.disconnect_notified() => Err(ProviderError::Cancelled),
            result = tokio::time::timeout_at(
                deadline,
                wire_session.send_single_prompt(input, responder),
            ) => result
                .map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
                .and_then(|r| r),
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
                if guard.entry.is_terminated() {
                    wire_session.cancel_and_reap(cancel_timeout).await;
                    Err(ProviderError::Cancelled)?;
                }
                let next_item = tokio::select! {
                    biased;
                    () = guard.entry.interrupt_wake.notified() => Err(ProviderError::Cancelled),
                    () = guard.entry.ui_session.disconnect_notified() => Err(ProviderError::Cancelled),
                    item = tokio::time::timeout_at(deadline, stream.next()) => {
                        item.map_err(|_| ProviderError::Classified(crate::AiProviderFailureCategory::Timeout))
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
        let entry = {
            let map = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match map.get(binding) {
                Some(Slot::Launching(pending)) => {
                    pending.cancelled.store(true, Ordering::Release);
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
        remove_exact_entry(&self.table, binding, &entry);
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        _reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        let entry = {
            let mut map = self.table.lock().map_err(|_| ProviderError::Rejected)?;
            match map.get(binding) {
                Some(Slot::Launching(pending)) => {
                    pending.cancelled.store(true, Ordering::Release);
                    pending.wake.notify_waiters();
                    return Ok(AiProviderRunCloseOutcome::Closed);
                }
                Some(Slot::Installed(entry)) => {
                    if entry.owner_fingerprint != binding.owner_fingerprint() {
                        return Err(ProviderError::Rejected);
                    }
                    let entry = entry.clone();
                    entry.mark_interrupted();
                    map.remove(binding);
                    entry
                }
                None => return Ok(AiProviderRunCloseOutcome::NotActive),
            }
        };
        entry.session.cancel_and_reap(self.cancel_timeout).await;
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
