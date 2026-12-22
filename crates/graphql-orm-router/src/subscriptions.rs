use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    rc::{Rc, Weak},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use hive_router::ntex::{
    self, SharedCfg,
    http::{StatusCode, body::BodySize, h1, header},
    io::{DispatchItem, Dispatcher, IoRef, Reason, Waiter},
    rt,
    service::{Ctx, Pipeline, Service, fn_service, service},
    time::Seconds,
    web::{HttpRequest, HttpResponse, ws},
    ws as ntex_ws,
};
use serde_json::{Value, json};

mod internal_frame;
mod recovery;

use internal_frame::{
    InternalFrame, InternalWsCodec, ParsedEnvelope, extract_prefix_id, scan_envelope,
};
use recovery::{
    PrivateSink, Recovery, VANISHED_OPERATION_CHECK, abandon_private_connection,
    answer_vanished_operations, forward_subscribe_contained, private_connection_ended,
    recovery_message, replace_private_connection, spawn_connection_task,
};

use crate::containment::contain;
use crate::document_limits::{DocumentLimits, DocumentSchema, is_selected};
use crate::drain::Drain;
use crate::lifecycle::GraphLifecycle;
use crate::{
    AuthenticationErrorKind, AuthenticationProvider, RouterError, RouterErrorKind,
    SubscriptionConfig, metrics::RouterMetrics,
};

pub(crate) const INTERNAL_SUBSCRIPTION_HEADER: &str = "x-graphql-orm-router-internal";
pub(crate) const INTERNAL_SUBSCRIPTION_CONNECTION_HEADER: &str = "x-graphql-orm-router-connection";
pub(crate) const INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: &str = "graphqlOrmRouterVariables";
const GRAPHQL_TRANSPORT_WS: &str = "graphql-transport-ws";
const MAX_AUTHORIZATION_VARIABLE_BYTES: usize = 4 * 1024;
/// Lower bound on the per-connection loopback subscription bridge queue
/// between Hive's internal WebSocket and the public socket. Matches the
/// default `broadcast_capacity` (`32`).
const MIN_BRIDGE_QUEUE_CAPACITY: usize = 32;
/// Upper bound on the per-connection loopback subscription bridge queue.
const MAX_BRIDGE_QUEUE_CAPACITY: usize = 4_096;
/// Headroom reserved inside each connection's result buffer budget
/// (`max_result_bytes + 64 KiB`) so cutting off a stalled client can always
/// encode a WebSocket `Close` frame (code `1008`) without exceeding the hard
/// budget.
const CLOSE_FRAME_HEADROOM: usize = 64;
const RESPONSE_TOO_LARGE_MESSAGE: &str =
    "GraphQL WebSocket response exceeds the maximum frame size";
const RESPONSE_TOO_LARGE_CODE: &str = "RESPONSE_TOO_LARGE";
const RESPONSE_BUFFER_EXCEEDED_MESSAGE: &str =
    "WebSocket connection response buffer limit exceeded";
const RESPONSE_BUFFER_EXCEEDED_CODE: &str = "RESPONSE_BUFFER_EXCEEDED";
const STALLED_CLIENT_CLOSE_CODE: u16 = 1008;
const STALLED_CLIENT_CLOSE_REASON: &str = "Response buffer exceeded";
const MAX_AUTHORIZATION_VARIABLE_VALUE_BYTES: usize = 1024;
/// Grace period after a server-initiated WebSocket `Close` frame for the
/// client to complete the closing handshake before the router shuts down the
/// underlying transport.
const CLOSE_HANDSHAKE_GRACE: Duration = Duration::from_secs(1);

/// Out-of-band continuity binding handed off from the private WebSocket bridge
/// to Hive's `on_graphql_params` hook without consuming WebSocket frame or
/// authorization-projection bytes.
pub(crate) struct PendingContinuityBinding {
    pub(crate) operation_id: Option<crate::subscription_continuity::ContinuityOperationId>,
    bound: hive_router::tokio::sync::oneshot::Sender<Option<recovery::OperationLife>>,
}

impl PendingContinuityBinding {
    /// Tells the gateway that Hive has taken the operation.
    ///
    /// The server runs a message up to its first wait as part of the
    /// connection, so a panic there would end the connection and every
    /// operation on it. Waiting once moves an operation that runs next to others into
    /// a task of its own before Hive works on it.
    pub(crate) async fn bind(self, life: Option<recovery::OperationLife>) {
        // The gateway may have given up on the operation.
        let _ = self.bound.send(life);
        hive_router::tokio::task::yield_now().await;
    }
}

/// Per-connection out-of-band slot shared between one private bridge socket
/// and its paired Hive `PluginContext`.
#[derive(Default)]
pub(crate) struct InternalConnectionContinuity {
    pending: Mutex<Option<PendingContinuityBinding>>,
}

impl InternalConnectionContinuity {
    pub(crate) fn install(
        &self,
        operation_id: Option<crate::subscription_continuity::ContinuityOperationId>,
    ) -> hive_router::tokio::sync::oneshot::Receiver<Option<recovery::OperationLife>> {
        let (tx, rx) = hive_router::tokio::sync::oneshot::channel();
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *pending = Some(PendingContinuityBinding {
            operation_id,
            bound: tx,
        });
        rx
    }

    pub(crate) fn take(&self) -> Option<PendingContinuityBinding> {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
    }

    fn clear(&self) {
        self.pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
    }
}

pub(crate) struct PendingConnectionGuard {
    connections: Arc<Mutex<HashMap<String, Arc<InternalConnectionContinuity>>>>,
    token: String,
}

impl Drop for PendingConnectionGuard {
    fn drop(&mut self) {
        self.connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.token);
    }
}

#[derive(Clone)]
pub(crate) struct InternalSubscriptionEndpoint {
    pub(crate) path: String,
    secret: String,
    pub(crate) continuity: crate::subscription_continuity::Continuity,
    connections: Arc<Mutex<HashMap<String, Arc<InternalConnectionContinuity>>>>,
}

impl InternalSubscriptionEndpoint {
    pub(crate) fn generate() -> Result<Self, RouterError> {
        // The path and the secret come from separate random draws, so the
        // path, which reaches routing and logs, says nothing about the secret.
        let mut path = [0_u8; 16];
        let mut secret = [0_u8; 32];
        getrandom::fill(&mut path)
            .and_then(|()| getrandom::fill(&mut secret))
            .map_err(|_| {
                RouterError::new(
                    RouterErrorKind::Runtime,
                    "failed to initialize the private subscription transport",
                )
            })?;
        let hex = |bytes: &[u8]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        Ok(Self {
            path: format!("/_graphql-orm-router/{}/websocket", hex(&path)),
            secret: hex(&secret),
            continuity: Default::default(),
            connections: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    pub(crate) fn authorizes(&self, path: &str, supplied: Option<&str>) -> bool {
        use subtle::ConstantTimeEq as _;
        path != self.path
            || supplied.is_some_and(|supplied| {
                bool::from(supplied.as_bytes().ct_eq(self.secret.as_bytes()))
            })
    }

    fn register_connection(
        &self,
    ) -> Result<
        (
            String,
            Arc<InternalConnectionContinuity>,
            PendingConnectionGuard,
        ),
        (),
    > {
        let mut raw = [0_u8; 16];
        getrandom::fill(&mut raw).map_err(|_| ())?;
        let token = raw
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let slot = Arc::new(InternalConnectionContinuity::default());
        self.connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(token.clone(), slot.clone());
        let guard = PendingConnectionGuard {
            connections: self.connections.clone(),
            token: token.clone(),
        };
        Ok((token, slot, guard))
    }

    pub(crate) fn take_connection(&self, token: &str) -> Option<Arc<InternalConnectionContinuity>> {
        self.connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(token)
    }

    #[cfg(test)]
    pub(crate) fn secret(&self) -> &str {
        &self.secret
    }

    #[cfg(test)]
    pub(crate) fn register_connection_for_test(
        &self,
    ) -> (
        String,
        Arc<InternalConnectionContinuity>,
        PendingConnectionGuard,
    ) {
        self.register_connection()
            .expect("test connection token should register")
    }

    #[cfg(test)]
    pub(crate) fn pending_connection_count(&self) -> usize {
        self.connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }
}

impl std::fmt::Debug for InternalSubscriptionEndpoint {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InternalSubscriptionEndpoint")
            .field("path", &"[private]")
            .field("secret", &"[redacted]")
            .finish()
    }
}

pub(crate) struct SubscriptionGateway {
    persisted_documents: Option<crate::persisted::PersistedDocuments>,
    /// Whether refusals before any subgraph request carry `outcome: refused`.
    refusal_outcome: bool,
    document_limits: DocumentLimits,
    /// Serves the graph that operations are checked against.
    lifecycle: Option<Arc<GraphLifecycle>>,
    config: SubscriptionConfig,
    authentication: Arc<dyn AuthenticationProvider>,
    internal: InternalSubscriptionEndpoint,
    connect_address: SocketAddr,
    internal_url: String,
    /// Connections whose `connection_init` credential has validated.
    active_connections: AtomicUsize,
    /// Upgraded connections that have not authenticated yet. This budget is
    /// separate, so unauthenticated sockets never hold authenticated capacity.
    pending_connections: AtomicUsize,
    max_pending_connections: usize,
    active_operations: AtomicUsize,
    connection_attempts: ConnectionAttemptLimiter,
    metrics: Arc<RouterMetrics>,
    /// Shared authority/verification generation change signal for all
    /// connections on this gateway, avoiding per-connection 500 ms polling.
    authority_watch_tx: hive_router::tokio::sync::watch::Sender<u64>,
    authority_watch_state: Mutex<AuthorityWatchState>,
    drain: Drain,
}

/// Serializes shared authority-monitor startup, clean idle shutdown, and
/// abnormal drop cleanup so a concurrent subscriber can never observe a monitor
/// as running right before shutdown clears it.
#[derive(Default)]
struct AuthorityWatchState {
    /// Monotonic generation of the currently active monitor task, if any.
    active_generation: Option<u64>,
    /// Next monitor generation to assign on spawn.
    next_generation: u64,
}

impl SubscriptionGateway {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        config: SubscriptionConfig,
        authentication: Arc<dyn AuthenticationProvider>,
        internal: InternalSubscriptionEndpoint,
        bound_address: SocketAddr,
        metrics: Arc<RouterMetrics>,
        persisted_documents: Option<crate::persisted::PersistedDocuments>,
        refusal_outcome: bool,
        document_limits: DocumentLimits,
        lifecycle: Option<Arc<GraphLifecycle>>,
        drain: Drain,
    ) -> Arc<Self> {
        let connect_address = loopback_connect_address(bound_address);
        let internal_url = format!("ws://localhost:{}{}", connect_address.port(), internal.path);
        let connection_attempts =
            ConnectionAttemptLimiter::new(config.max_connection_attempts_per_second);
        let max_pending_connections = config.pending_connection_limit();
        let (authority_watch_tx, _) = hive_router::tokio::sync::watch::channel(0_u64);
        Arc::new(Self {
            persisted_documents,
            refusal_outcome,
            document_limits,
            lifecycle,
            config,
            authentication,
            internal,
            connect_address,
            internal_url,
            active_connections: AtomicUsize::new(0),
            pending_connections: AtomicUsize::new(0),
            max_pending_connections,
            active_operations: AtomicUsize::new(0),
            connection_attempts,
            metrics,
            authority_watch_tx,
            authority_watch_state: Mutex::new(AuthorityWatchState::default()),
            drain,
        })
    }

    /// Returns a shared receiver that notifies whenever the authentication
    /// provider's authority or verification key generation changes (including
    /// when a key set stops reporting a generation because it turned stale).
    /// Lazily spawns one gateway-wide monitor task while at least one receiver
    /// is alive.
    fn subscribe_authority_watch(
        self: &Arc<Self>,
    ) -> hive_router::tokio::sync::watch::Receiver<u64> {
        let (rx, _) = self.subscribe_authority_watch_with_handle();
        rx
    }

    fn subscribe_authority_watch_with_handle(
        self: &Arc<Self>,
    ) -> (
        hive_router::tokio::sync::watch::Receiver<u64>,
        Option<hive_router::tokio::task::JoinHandle<()>>,
    ) {
        // Capture baseline generations synchronously before locking or spawning
        // so any rotation committed before the monitor's first poll still wakes
        // every subscriber without holding the handover mutex across provider
        // trait calls.
        let baseline = (
            self.authentication.authority_generation(),
            self.authentication.verification_generation(),
        );
        let (rx, spawn_plan) = {
            let mut state = self
                .authority_watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let spawn_plan = if state.active_generation.is_none() {
                if let Ok(handle) = hive_router::tokio::runtime::Handle::try_current() {
                    if self.authority_watch_tx.receiver_count() > 0 {
                        // Respawning after an abnormal monitor exit (abort,
                        // panic, or worker shutdown) while earlier receivers
                        // remain open: trigger an immediate broadcast before
                        // subscribing the new receiver so already-open sockets
                        // re-check their recorded generations against current
                        // provider state.
                        self.authority_watch_tx
                            .send_modify(|seq| *seq = seq.wrapping_add(1));
                    }
                    let generation = state.next_generation;
                    state.next_generation = state.next_generation.wrapping_add(1);
                    state.active_generation = Some(generation);
                    Some((handle, generation))
                } else {
                    None
                }
            } else {
                None
            };
            let rx = self.authority_watch_tx.subscribe();
            (rx, spawn_plan)
        };
        let monitor = spawn_plan.map(|(handle, generation)| {
            let gateway = Arc::downgrade(self);
            let guard = AuthorityWatchGuard::new(gateway.clone(), generation);
            handle.spawn(async move {
                run_shared_authority_monitor(gateway, baseline, guard).await;
            })
        });
        (rx, monitor)
    }

    #[cfg(test)]
    fn authority_watch_started(&self) -> bool {
        self.authority_watch_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_generation
            .is_some()
    }

    /// Subscribes a watched connection to the shared authority monitor and
    /// immediately marks the receiver changed if a generation already moved
    /// between authentication and subscribing.
    fn subscribe_authority_watch_for(
        self: &Arc<Self>,
        authority: &ConnectionAuthority,
    ) -> hive_router::tokio::sync::watch::Receiver<u64> {
        let mut rx = self.subscribe_authority_watch();
        let already_changed = (authority.authority_generation.is_some()
            && self.authentication.authority_generation() != authority.authority_generation)
            || (authority.verification_generation.is_some()
                && self.authentication.verification_generation()
                    != authority.verification_generation);
        if already_changed {
            rx.mark_changed();
        }
        rx
    }

    fn bridge_queue_capacity(&self) -> usize {
        self.config
            .broadcast_capacity
            .clamp(MIN_BRIDGE_QUEUE_CAPACITY, MAX_BRIDGE_QUEUE_CAPACITY)
    }

    fn max_result_bytes(&self) -> usize {
        self.config.max_result_bytes()
    }

    fn internal_frame_max_bytes(&self) -> usize {
        self.config.internal_frame_max_bytes()
    }

    fn connection_result_text_limit_bytes(&self) -> usize {
        self.config
            .connection_result_buffer_bytes()
            .saturating_sub(CLOSE_FRAME_HEADROOM)
    }

    fn try_reserve_connection_attempt(&self) -> bool {
        self.connection_attempts.try_acquire()
    }

    fn authenticated_capacity_reached(&self) -> bool {
        self.active_connections.load(Ordering::Acquire) >= self.config.max_connections
    }

    /// Charges the authenticated budget. Call only after the credential
    /// validates.
    fn try_reserve_connection(self: &Arc<Self>) -> Option<ConnectionPermit> {
        self.try_reserve(Admission::Authenticated)
    }

    fn try_reserve_pending_connection(self: &Arc<Self>) -> Option<ConnectionPermit> {
        self.try_reserve(Admission::Pending)
    }

    fn try_reserve(self: &Arc<Self>, admission: Admission) -> Option<ConnectionPermit> {
        let (counter, maximum) = self.admission_budget(admission);
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= maximum {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    match admission {
                        Admission::Pending => self.metrics.websocket_pending(),
                        Admission::Authenticated => self.metrics.websocket_connected(),
                    }
                    return Some(ConnectionPermit {
                        gateway: self.clone(),
                        admission,
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }

    fn admission_budget(&self, admission: Admission) -> (&AtomicUsize, usize) {
        match admission {
            Admission::Pending => (&self.pending_connections, self.max_pending_connections),
            Admission::Authenticated => (&self.active_connections, self.config.max_connections),
        }
    }

    fn add_operation(&self) {
        self.active_operations.fetch_add(1, Ordering::AcqRel);
        self.metrics.subscription_started();
    }

    fn remove_operations(&self, count: usize) {
        if count != 0 {
            self.active_operations.fetch_sub(count, Ordering::AcqRel);
            self.metrics.subscriptions_ended(count);
        }
    }
}

/// Token-bucket admission limiter shared by WebSocket upgrades and byte routes.
pub(crate) struct ConnectionAttemptLimiter {
    maximum_per_second: usize,
    state: Mutex<ConnectionAttemptState>,
}

struct ConnectionAttemptState {
    available: f64,
    last_refill: Instant,
}

impl ConnectionAttemptLimiter {
    pub(crate) fn new(maximum_per_second: usize) -> Self {
        Self::new_at(maximum_per_second, Instant::now())
    }

    fn new_at(maximum_per_second: usize, now: Instant) -> Self {
        Self {
            maximum_per_second,
            state: Mutex::new(ConnectionAttemptState {
                available: maximum_per_second as f64,
                last_refill: now,
            }),
        }
    }

    pub(crate) fn try_acquire(&self) -> bool {
        self.try_acquire_at(Instant::now())
    }

    fn try_acquire_at(&self, now: Instant) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let elapsed = now.saturating_duration_since(state.last_refill);
        state.last_refill = now;
        let capacity = self.maximum_per_second as f64;
        state.available = (state.available + elapsed.as_secs_f64() * capacity).min(capacity);
        if state.available < 1.0 {
            return false;
        }
        state.available -= 1.0;
        true
    }
}

fn loopback_connect_address(bound: SocketAddr) -> SocketAddr {
    match bound.ip() {
        IpAddr::V4(address) if address.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), bound.port())
        }
        IpAddr::V6(address) if address.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), bound.port())
        }
        _ => bound,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Admission {
    Pending,
    Authenticated,
}

struct ConnectionPermit {
    gateway: Arc<SubscriptionGateway>,
    admission: Admission,
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.gateway
            .admission_budget(self.admission)
            .0
            .fetch_sub(1, Ordering::AcqRel);
        match self.admission {
            Admission::Pending => self.gateway.metrics.websocket_pending_ended(),
            Admission::Authenticated => self.gateway.metrics.websocket_disconnected(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ConnectionPhase {
    WaitingForInit,
    Connecting,
    Ready,
    Closed,
}

/// Shared byte counter for frames currently queued in one connection's
/// subscription bridge channel.
#[derive(Clone, Default)]
struct BridgeQueueBytes(Rc<std::cell::Cell<usize>>);

impl BridgeQueueBytes {
    fn get(&self) -> usize {
        self.0.get()
    }

    fn try_reserve(&self, bytes: usize, unsent: usize, budget: usize) -> Option<QueuedBytesGuard> {
        let used = self.0.get().saturating_add(unsent);
        if used.saturating_add(bytes) > budget {
            return None;
        }
        self.0.set(self.0.get().saturating_add(bytes));
        Some(QueuedBytesGuard {
            counter: self.0.clone(),
            bytes,
        })
    }
}

struct QueuedBytesGuard {
    counter: Rc<std::cell::Cell<usize>>,
    bytes: usize,
}

impl Drop for QueuedBytesGuard {
    fn drop(&mut self) {
        self.counter
            .set(self.counter.get().saturating_sub(self.bytes));
    }
}

struct ConnectionState {
    gateway: Arc<SubscriptionGateway>,
    phase: ConnectionPhase,
    internal_sink: Option<ws::WsSink>,
    connection_continuity: Option<Arc<InternalConnectionContinuity>>,
    internal_closed: Option<hive_router::tokio::sync::watch::Receiver<bool>>,
    subscribe_gate: Arc<hive_router::tokio::sync::Mutex<()>>,
    pending_early_reply: Option<(String, hive_router::tokio::sync::oneshot::Sender<()>)>,
    /// Public operation IDs whose `subscribe` frame is queued behind authority
    /// checks or `subscribe_gate`, mapped to a monotonic arrival sequence so a
    /// pipelined `complete` cancels the queued subscribe before it can reserve
    /// a slot or reach Hive, and a later reuse of the same ID gets a new
    /// sequence.
    pending_subscribes: BTreeMap<String, u64>,
    next_pending_subscribe: u64,
    operations: BTreeMap<String, Operation>,
    /// Reverse index from Hive internal operation ID to public client operation ID
    /// so every bridge frame resolves in O(1) instead of scanning `operations`.
    internal_to_public: HashMap<String, String>,
    next_operation: u64,
    local_loss: hive_router::tokio::sync::watch::Sender<u64>,
    queue_bytes: BridgeQueueBytes,
    /// Bytes reserved inside the connection result buffer budget for trailing
    /// `complete` frames of admitted one-shot operations until each operation
    /// completes, fails, is cancelled, or the connection closes.
    reserved_complete_bytes: usize,
    permit: Option<ConnectionPermit>,
    /// Present when the connection's scopes or verification key set can change
    /// while the socket stays open.
    authority: Option<ConnectionAuthority>,
    /// The public socket, once initialised, so any authority check can end
    /// subscriptions on it.
    public_sink: Option<PublicWsSink>,
    /// Timestamp of the most recent valid client frame (including protocol pong).
    last_activity: Instant,
    recovery: Recovery,
    /// Wakes [`spawn_shutdown_watch`] whenever an operation has ended.
    operation_ended: Rc<hive_router::tokio::sync::Notify>,
}

/// Sink for the public WebSocket transport configured with the router's
/// bounded `ws::Codec`.
#[derive(Clone, Debug)]
struct PublicWsSink {
    io: IoRef,
    codec: ntex_ws::Codec,
}

impl PublicWsSink {
    fn new(io: IoRef, codec: ntex_ws::Codec) -> Self {
        Self { io, codec }
    }

    fn io(&self) -> &IoRef {
        &self.io
    }

    /// Exact unsent bytes currently buffered in this public socket's
    /// transport-facing write buffer, without double-counting when source and
    /// destination share one unfiltered buffer. Pages a completion-based
    /// backend holds mid-write are not visible here; the polling backends the
    /// router runs on hand none out across an await.
    fn unsent_bytes(&self) -> usize {
        self.io.with_write_dst(|buf| buf.len())
    }

    async fn send(&self, item: ws::Message) -> Result<(), ntex_ws::error::ProtocolError> {
        let is_close = matches!(item, ws::Message::Close(_));
        let already_closed = self.codec.is_closed();
        let result = self.io.encode(item, &self.codec);
        if is_close {
            if already_closed || result.is_err() {
                self.io.close();
            } else {
                self.schedule_transport_close();
            }
        }
        result
    }

    fn schedule_transport_close(&self) {
        let io = self.io.clone();
        rt::spawn(async move {
            hive_router::tokio::select! {
                _ = hive_router::tokio::time::sleep(CLOSE_HANDSHAKE_GRACE) => {
                    io.close();
                }
                _ = io.on_disconnect() => {}
            }
        });
    }

    fn on_disconnect(&self) -> Waiter<'static> {
        self.io.on_disconnect()
    }
}

/// The retained bearer of a connection whose expanded scopes or verification
/// key set may change while the socket stays open. Never logged.
struct ConnectionAuthority {
    bearer: String,
    valid_until: Option<std::time::Instant>,
    authority_generation: Option<u64>,
    verification_generation: Option<u64>,
    scopes: Vec<String>,
}

impl ConnectionAuthority {
    fn from_principal(
        bearer: &str,
        principal: &crate::AuthenticatedPrincipal,
        verification_generation: Option<u64>,
    ) -> Option<Self> {
        let valid_until = principal.authority_valid_until();
        let authority_generation = principal.authority_generation();
        (valid_until.is_some()
            || authority_generation.is_some()
            || verification_generation.is_some())
        .then(|| ConnectionAuthority {
            bearer: bearer.to_owned(),
            valid_until,
            authority_generation,
            verification_generation,
            scopes: principal.scopes().to_vec(),
        })
    }
}

/// What a re-check of the connection's authority found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AuthorityCheck {
    /// Still valid with the same effective scopes.
    Unchanged,
    /// Re-expanded to different effective scopes.
    ScopesChanged,
    /// Could not be confirmed for now, such as an expanded-scope authority
    /// (role catalogue) past its staleness limit. The socket stays open.
    Unavailable,
    /// Credential is no longer valid, or the tracked verification key set can
    /// no longer verify it (keys rotated or removed, or stale after failed
    /// refreshes). The socket closes with `4401`.
    InvalidCredential,
}

/// How often a connection whose authority has lapsed checks it again.
const AUTHORITY_RETRY: std::time::Duration = std::time::Duration::from_millis(500);
/// Fallback poll interval for the gateway-wide shared authority monitor when
/// there is no push notification (for example, TTL-based key-set staleness or
/// custom providers without [`AuthenticationProvider::wait_for_authority_change`]).
/// Each poll performs lock-free provider generation reads; for
/// `JwksAuthenticationProvider`, the key generation read also checks key-set
/// freshness from the cached snapshot.
const AUTHORITY_GENERATION_POLL: std::time::Duration = std::time::Duration::from_millis(500);

struct Operation {
    internal_id: String,
    epoch: u64,
    subscription: bool,
    lost: bool,
    /// Set once an oversized subscription frame has been queued behind earlier
    /// events so trailing frames are dropped while earlier events drain in order.
    oversized_queued: bool,
    /// Trailing `complete` reserve held in `ConnectionState::reserved_complete_bytes`
    /// while an admitted one-shot waits for its engine `complete` frame.
    complete_reserve_bytes: usize,
    continuity: Option<crate::subscription_continuity::OperationContinuityHandle>,
    /// Whether Hive still works on the operation, once it has accepted it.
    life: Option<recovery::OperationLife>,
}

struct ConnectionTermination {
    first: bool,
    internal_sink: Option<PrivateSink>,
}

impl ConnectionState {
    fn operation_lost(&self, operation: &Operation) -> bool {
        operation.subscription
            && (operation.lost
                || operation.continuity.as_ref().is_some_and(
                    crate::subscription_continuity::OperationContinuityHandle::is_lost,
                )
                || operation.epoch != self.gateway.internal.continuity.epoch())
    }

    fn lose_connection_subscriptions(&mut self) {
        for operation in self
            .operations
            .values_mut()
            .filter(|operation| operation.subscription)
        {
            operation.lost = true;
        }
        self.local_loss
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    /// Re-checks the connection's credential and externally expanded scopes.
    /// The retained bearer is authenticated again once a deadline passes or
    /// the provider reports a newer authority or verification key generation,
    /// so removals and key rotations apply to established sockets.
    fn confirm_authority(&mut self) -> AuthorityCheck {
        let provider = self.gateway.authentication.clone();
        let Some(authority) = &mut self.authority else {
            return AuthorityCheck::Unchanged;
        };
        let authority_generation_changed = authority.authority_generation.is_some()
            && provider.authority_generation() != authority.authority_generation;
        let verification_generation_changed = authority.verification_generation.is_some()
            && provider.verification_generation() != authority.verification_generation;
        let deadline_elapsed = authority
            .valid_until
            .is_some_and(|valid_until| provider.monotonic_now() >= valid_until);
        if !authority_generation_changed && !verification_generation_changed && !deadline_elapsed {
            return AuthorityCheck::Unchanged;
        }
        // A tracked key set that no longer reports a generation (for example,
        // a JWKS cache past its TTL after failed refreshes) cannot confirm
        // the retained credential, so the socket is closed like a revocation.
        let tracked = authority.verification_generation.is_some();
        let verification_lost = tracked && provider.verification_generation().is_none();
        let (principal, verified_generation) =
            match provider.authenticate_bearer_with_generation(&authority.bearer) {
                Ok(verified) => verified,
                Err(error)
                    if verification_lost
                        || error.kind() == AuthenticationErrorKind::InvalidCredential
                        || (tracked && provider.verification_generation().is_none()) =>
                {
                    return AuthorityCheck::InvalidCredential;
                }
                Err(_) => return AuthorityCheck::Unavailable,
            };
        let changed = principal.scopes() != authority.scopes.as_slice();
        let bearer = std::mem::take(&mut authority.bearer);
        // Record the generation that verified the credential; keep the old
        // one if the provider reported none, so key rotations stay watched.
        let verified_generation = verified_generation.or(authority.verification_generation);
        match ConnectionAuthority::from_principal(&bearer, &principal, verified_generation) {
            Some(renewed) => *authority = renewed,
            None => self.authority = None,
        }
        if changed {
            AuthorityCheck::ScopesChanged
        } else {
            AuthorityCheck::Unchanged
        }
    }

    /// Ends every subscription after the connection's authority lapsed or its
    /// effective scopes changed, and returns their public and internal IDs.
    /// One-shot operations finish.
    fn end_subscriptions_for_lapsed_authority(&mut self) -> Vec<(String, String)> {
        let ended = self
            .operations
            .iter()
            .filter(|(_, operation)| operation.subscription)
            .map(|(id, operation)| (id.clone(), operation.internal_id.clone()))
            .collect::<Vec<_>>();
        for (id, _) in &ended {
            self.remove_operation(id);
        }
        ended
    }

    fn insert_operation(&mut self, public_id: String, operation: Operation) {
        let internal_id = operation.internal_id.clone();
        let added_reserve = operation.complete_reserve_bytes;
        if let Some(previous) = self.operations.insert(public_id.clone(), operation) {
            self.reserved_complete_bytes = self
                .reserved_complete_bytes
                .saturating_sub(previous.complete_reserve_bytes);
            self.internal_to_public.remove(&previous.internal_id);
        } else {
            self.gateway.add_operation();
        }
        self.reserved_complete_bytes = self.reserved_complete_bytes.saturating_add(added_reserve);
        self.internal_to_public.insert(internal_id, public_id);
    }

    fn hold_complete_reserve(&mut self, internal_id: &str, reserve: usize) {
        let Some(operation) = self.operation_by_internal_id_mut(internal_id) else {
            return;
        };
        let previous = std::mem::replace(&mut operation.complete_reserve_bytes, reserve);
        self.reserved_complete_bytes = self
            .reserved_complete_bytes
            .saturating_sub(previous)
            .saturating_add(reserve);
    }

    fn operation_by_internal_id_mut(&mut self, internal_id: &str) -> Option<&mut Operation> {
        let public_id = self.internal_to_public.get(internal_id)?;
        self.operations.get_mut(public_id)
    }

    fn public_id_for_internal(&self, internal_id: &str) -> Option<&str> {
        self.internal_to_public.get(internal_id).map(String::as_str)
    }

    fn remove_operation(&mut self, id: &str) {
        if let Some(operation) = self.operations.remove(id) {
            self.reserved_complete_bytes = self
                .reserved_complete_bytes
                .saturating_sub(operation.complete_reserve_bytes);
            self.internal_to_public.remove(&operation.internal_id);
            self.gateway.remove_operations(1);
            self.operation_ended.notify_one();
        }
    }

    fn terminate(&mut self) -> ConnectionTermination {
        if self.phase == ConnectionPhase::Closed {
            return ConnectionTermination {
                first: false,
                internal_sink: None,
            };
        }
        self.phase = ConnectionPhase::Closed;
        self.pending_subscribes.clear();
        self.recovery = Recovery::default();
        self.reserved_complete_bytes = 0;
        self.gateway.remove_operations(self.operations.len());
        self.operations.clear();
        self.operation_ended.notify_one();
        let open = self.internal_to_public.drain().map(|(id, _)| id).collect();
        self.permit.take();
        ConnectionTermination {
            first: true,
            internal_sink: self
                .internal_sink
                .take()
                .map(|sink| PrivateSink { sink, open }),
        }
    }

    fn terminate_and_close_internal(&mut self) {
        self.terminate_and_close_internal_once();
    }

    fn terminate_and_close_internal_once(&mut self) -> bool {
        let termination = self.terminate();
        if let Some(internal) = termination.internal_sink {
            let metrics = self.gateway.metrics.clone();
            rt::spawn(async move {
                send_best_effort(
                    &internal,
                    close_message(1000, "Client disconnected"),
                    &metrics,
                )
                .await;
            });
        }
        termination.first
    }

    fn terminate_with_public_close(&mut self, code: u16, description: &str) -> Option<ws::Message> {
        self.terminate_and_close_internal_once()
            .then(|| close_message(code, description))
    }
}

impl Drop for ConnectionState {
    fn drop(&mut self) {
        self.reserved_complete_bytes = 0;
        self.gateway.remove_operations(self.operations.len());
        self.operations.clear();
        self.internal_to_public.clear();
        self.permit.take();
    }
}

type SharedConnectionState = Rc<RefCell<ConnectionState>>;

pub(crate) async fn websocket_index(
    req: HttpRequest,
    gateway: Arc<SubscriptionGateway>,
) -> Result<HttpResponse, ntex_ws::error::HandshakeError> {
    // Reject requests carrying duplicate Authorization headers consistently
    // with the HTTP GraphQL, admin, and byte-route endpoints.
    let mut authorizations = req.headers().get_all(header::AUTHORIZATION);
    if authorizations.next().is_some() && authorizations.next().is_some() {
        gateway.metrics.websocket_rejected();
        return Ok(HttpResponse::Unauthorized().build());
    }
    if gateway.drain.is_stopping() {
        gateway.metrics.websocket_rejected();
        return Ok(HttpResponse::ServiceUnavailable().build());
    }
    if !gateway.try_reserve_connection_attempt() {
        gateway.metrics.websocket_rejected();
        return Ok(HttpResponse::TooManyRequests()
            .set_header("retry-after", "1")
            .build());
    }
    // Refuse early when authenticated capacity is already full; checking it
    // uses no budget. The upgrade itself holds only a pre-authentication slot.
    if gateway.authenticated_capacity_reached() {
        gateway.metrics.websocket_rejected();
        return Ok(HttpResponse::ServiceUnavailable().build());
    }
    let Some(permit) = gateway.try_reserve_pending_connection() else {
        gateway.metrics.websocket_rejected();
        return Ok(HttpResponse::ServiceUnavailable().build());
    };
    let accepted = ws::subprotocols(&req)
        .any(|protocol| protocol == GRAPHQL_TRANSPORT_WS)
        .then_some(GRAPHQL_TRANSPORT_WS);
    start_websocket(req, accepted, gateway, permit).await
}

/// Codec of the public socket. One bound covers a frame and a whole message,
/// because a fragmented message is refused at its first fragment. Ntex 4 adds
/// a separate 4 MiB message default that would undercut a larger setting.
fn public_codec(max_client_message_bytes: usize) -> ntex_ws::Codec {
    ntex_ws::Codec::new()
        .max_size(max_client_message_bytes)
        .max_message_size(max_client_message_bytes)
}

/// Starts the public WebSocket dispatcher with `ws::Codec` bounded to the
/// configured `max_client_message_bytes` so oversized frames are refused from
/// their header before their payload is buffered into memory.
async fn start_websocket(
    req: HttpRequest,
    subprotocol: Option<&str>,
    gateway: Arc<SubscriptionGateway>,
    permit: ConnectionPermit,
) -> Result<HttpResponse, ntex_ws::error::HandshakeError> {
    let mut res = ntex_ws::handshake(req.head())?;
    if let Some(protocol) = subprotocol {
        res.set_header(header::SEC_WEBSOCKET_PROTOCOL, protocol);
    }
    let res = res.build().into_parts().0;
    let item = req
        .head()
        .take_io()
        .ok_or(ntex_ws::error::HandshakeError::NoWebsocketUpgrade)?;
    let io = item.0;
    let h1_codec = item.1;
    io.encode(h1::Message::Item((res, BodySize::Empty)), &h1_codec)
        .map_err(|_| ntex_ws::error::HandshakeError::NoWebsocketUpgrade)?;

    let codec = public_codec(gateway.config.max_client_message_bytes);
    let sink = PublicWsSink::new(io.get_ref(), codec.clone());
    let service =
        create_connection_service(sink.clone(), gateway, permit, subprotocol.is_some()).await;
    // The dispatcher gets a task of its own, so the HTTP request ends here and
    // its disconnect guard never drops a dispatcher that is still closing the
    // upstream connection. Ntex does not count such a task as work in progress;
    // `spawn_shutdown_watch` makes a graceful shutdown wait for it.
    // The socket has no transport keep-alive, and the client may stay silent;
    // the router's own timers bound it instead.
    rt::spawn(async move {
        let _ = Dispatcher::new(io, codec, Pipeline::new((), service))
            .keepalive_timeout(Seconds::ZERO)
            .skip_first_frame_timeout()
            .await;
    });
    Ok(HttpResponse::new(StatusCode::OK))
}

struct WebSocketDispatchService<S> {
    srv: S,
    sink: PublicWsSink,
    state: SharedConnectionState,
}

impl<S> Service<(), DispatchItem<ntex_ws::Codec>> for WebSocketDispatchService<S>
where
    S: Service<(), ws::Frame, Res = Option<ws::Message>, Error = io::Error>,
{
    type Res = Option<ws::Message>;
    type Error = ntex_ws::error::WsError<io::Error>;

    ntex::forward!((), srv, map_err = ntex_ws::error::WsError::Service);

    async fn call(
        &self,
        req: DispatchItem<ntex_ws::Codec>,
        ctx: Ctx<'_, Self, ()>,
    ) -> Result<Self::Res, Self::Error> {
        match req {
            DispatchItem::Item(item) => {
                let close_after = matches!(item, ws::Frame::Close(_));
                let result = ctx
                    .call(&self.srv, item)
                    .await
                    .map_err(ntex_ws::error::WsError::Service);
                if close_after {
                    let sink = self.sink.clone();
                    rt::spawn(async move { sink.io().close() });
                } else if matches!(result, Ok(Some(ws::Message::Close(_)))) {
                    self.sink.schedule_transport_close();
                }
                result
            }
            DispatchItem::Control(_) => Ok(None),
            DispatchItem::Stop(Reason::Decoder(ntex_ws::error::ProtocolError::Overflow)) => {
                let close = self
                    .state
                    .borrow_mut()
                    .terminate_with_public_close(4400, "Client message is too large");
                if close.is_some() {
                    self.sink.schedule_transport_close();
                }
                Ok(close)
            }
            DispatchItem::Stop(Reason::Decoder(error) | Reason::Encoder(error)) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Err(ntex_ws::error::WsError::Protocol(error))
            }
            // The dispatcher already holds the service error it reports here.
            DispatchItem::Stop(Reason::Service) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Ok(None)
            }
            DispatchItem::Stop(Reason::WriteTimeout) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Err(ntex_ws::error::WsError::WriteTimeout)
            }
            DispatchItem::Stop(Reason::KeepAlive) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Err(ntex_ws::error::WsError::KeepAlive)
            }
            DispatchItem::Stop(Reason::ReadTimeout) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Err(ntex_ws::error::WsError::ReadTimeout)
            }
            DispatchItem::Stop(Reason::Io(error)) => {
                self.state.borrow_mut().terminate_and_close_internal();
                Err(ntex_ws::error::WsError::Disconnected(error))
            }
        }
    }
}

async fn create_connection_service(
    sink: PublicWsSink,
    gateway: Arc<SubscriptionGateway>,
    permit: ConnectionPermit,
    accepted_subprotocol: bool,
) -> impl Service<
    (),
    DispatchItem<ntex_ws::Codec>,
    Res = Option<ws::Message>,
    Error = ntex_ws::error::WsError<io::Error>,
> + use<> {
    let state = Rc::new(RefCell::new(ConnectionState {
        gateway: gateway.clone(),
        phase: ConnectionPhase::WaitingForInit,
        internal_sink: None,
        connection_continuity: None,
        internal_closed: None,
        subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
        pending_early_reply: None,
        pending_subscribes: BTreeMap::new(),
        next_pending_subscribe: 0,
        operations: BTreeMap::new(),
        internal_to_public: HashMap::new(),
        next_operation: 0,
        local_loss: hive_router::tokio::sync::watch::channel(0).0,
        queue_bytes: BridgeQueueBytes::default(),
        reserved_complete_bytes: 0,
        permit: Some(permit),
        authority: None,
        public_sink: None,
        last_activity: Instant::now(),
        recovery: Recovery::default(),
        operation_ended: Rc::default(),
    }));

    spawn_continuity_watch(
        Rc::downgrade(&state),
        sink.clone(),
        gateway.internal.continuity.subscribe(),
    );

    if accepted_subprotocol {
        spawn_shutdown_watch(Rc::downgrade(&state), sink.clone(), &gateway.drain);
        spawn_connection_init_timeout(
            Rc::downgrade(&state),
            sink.clone(),
            gateway.config.connection_init_timeout,
        );
    } else {
        state.borrow_mut().terminate_and_close_internal();
        send_best_effort(
            &sink,
            close_message(4406, "Subprotocol not acceptable"),
            &gateway.metrics,
        )
        .await;
    }

    let service_state = state.clone();
    let service_sink = sink.clone();
    let frames = fn_service(move |frame| {
        let state = service_state.clone();
        let sink = service_sink.clone();
        async move {
            let handled = handle_frame(frame, sink, state.clone());
            match contain("WebSocket message", handled).await {
                Some(reply) => reply,
                None => Ok(state.borrow_mut().close_after_panic()),
            }
        }
    });
    let shutdown_state = state.clone();
    let shutdown = async move |(): &()| {
        let termination = shutdown_state.borrow_mut().terminate();
        if let Some(internal) = termination.internal_sink {
            let metrics = shutdown_state.borrow().gateway.metrics.clone();
            send_best_effort(
                &internal,
                close_message(1000, "Client disconnected"),
                &metrics,
            )
            .await;
        }
    };
    WebSocketDispatchService {
        srv: service(frames).shutdown(shutdown),
        sink,
        state,
    }
}

fn spawn_connection_init_timeout(
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    timeout: std::time::Duration,
) {
    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        hive_router::tokio::time::sleep(timeout).await;
        let Some(state) = state.upgrade() else {
            return;
        };
        let (termination, metrics) = {
            let mut state = state.borrow_mut();
            if state.phase != ConnectionPhase::WaitingForInit {
                return;
            }
            (state.terminate(), state.gateway.metrics.clone())
        };
        if let Some(internal) = termination.internal_sink {
            send_best_effort(
                &internal,
                close_message(1000, "Connection initialization timed out"),
                &metrics,
            )
            .await;
        }
        if termination.first {
            send_best_effort(
                &sink,
                close_message(4408, "Connection initialisation timeout"),
                &metrics,
            )
            .await;
        }
    };
    spawn_connection_task(
        "WebSocket initialisation timeout",
        watched,
        watched_sink,
        task,
    );
}

/// Ends a connection when the router shuts down. Queries and mutations that it
/// already accepted finish first; subscriptions and idle sessions do not delay
/// the shutdown. Until the socket has its last bytes, the connection keeps all
/// workers running, because Ntex does not count upgraded connections.
fn spawn_shutdown_watch(state: Weak<RefCell<ConnectionState>>, sink: PublicWsSink, drain: &Drain) {
    let active = drain.track();
    let drain = drain.clone();
    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        let _active = active;
        hive_router::tokio::select! {
            () = drain.stopping() => {}
            _ = sink.on_disconnect() => return,
        }
        let (close, metrics) = loop {
            let Some(state) = state.upgrade() else {
                return;
            };
            let ended = {
                let mut state = state.borrow_mut();
                if state.operations.values().all(|one| one.subscription) {
                    let close = state.terminate_with_public_close(1001, "Router is shutting down");
                    break (close, state.gateway.metrics.clone());
                }
                state.operation_ended.clone()
            };
            drop(state);
            // An ending operation leaves the state right before its last
            // message enters the write buffer, without a wait in between. So
            // this task, on the same thread, only runs after that message.
            hive_router::tokio::select! {
                () = ended.notified() => {}
                _ = sink.on_disconnect() => return,
            }
        };
        if let Some(close) = close {
            send_best_effort(&sink, close, &metrics).await;
        }
        let written = async {
            while sink.unsent_bytes() != 0 && !sink.io().is_closed() {
                hive_router::tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        // A client that has stopped reading does not hold the shutdown.
        let _ = hive_router::tokio::time::timeout(CLOSE_HANDSHAKE_GRACE, written).await;
    };
    spawn_connection_task("WebSocket shutdown", watched, watched_sink, task);
}

fn spawn_expiry(
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    expires_at: SystemTime,
    now: SystemTime,
) {
    let delay = expires_at.duration_since(now).unwrap_or_default();
    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        hive_router::tokio::select! {
            _ = hive_router::tokio::time::sleep(delay) => {}
            _ = sink.on_disconnect() => return,
        }
        let Some(state) = state.upgrade() else {
            return;
        };
        let termination = state.borrow_mut().terminate();
        let metrics = state.borrow().gateway.metrics.clone();
        if let Some(internal) = termination.internal_sink {
            send_best_effort(
                &internal,
                close_message(1000, "Credential expired"),
                &metrics,
            )
            .await;
        }
        if termination.first {
            send_best_effort(
                &sink,
                close_message(4401, "Bearer credential expired"),
                &metrics,
            )
            .await;
        }
    };
    spawn_connection_task("WebSocket credential expiry", watched, watched_sink, task);
}

async fn handle_frame(
    frame: ws::Frame,
    sink: PublicWsSink,
    state: SharedConnectionState,
) -> Result<Option<ws::Message>, io::Error> {
    if !matches!(frame, ws::Frame::Close(_)) && state.borrow().phase == ConnectionPhase::Closed {
        return Ok(None);
    }
    match frame {
        ws::Frame::Text(bytes) => {
            state.borrow_mut().last_activity = Instant::now();
            let max_bytes = state.borrow().gateway.config.max_client_message_bytes;
            if bytes.len() > max_bytes {
                return Ok(state
                    .borrow_mut()
                    .terminate_with_public_close(4400, "Client message is too large"));
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                return Ok(state
                    .borrow_mut()
                    .terminate_with_public_close(4400, "Invalid client message"));
            };
            Ok(handle_text(text, sink, state).await)
        }
        ws::Frame::Ping(bytes) => {
            state.borrow_mut().last_activity = Instant::now();
            Ok(Some(ws::Message::Pong(bytes)))
        }
        ws::Frame::Pong(_) => {
            state.borrow_mut().last_activity = Instant::now();
            Ok(None)
        }
        ws::Frame::Close(reason) => {
            let termination = state.borrow_mut().terminate();
            if let Some(internal) = termination.internal_sink {
                let metrics = state.borrow().gateway.metrics.clone();
                send_best_effort(&internal, ws::Message::Close(reason.clone()), &metrics).await;
            }
            Ok(termination.first.then(|| ws::Message::Close(reason)))
        }
        ws::Frame::Binary(_) | ws::Frame::Continuation(_) => Ok(state
            .borrow_mut()
            .terminate_with_public_close(4400, "Text messages are required")),
    }
}

async fn handle_text(
    text: &str,
    sink: PublicWsSink,
    state: SharedConnectionState,
) -> Option<ws::Message> {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4400, "Invalid client message");
    };
    let Some(message_type) = message.get("type").and_then(Value::as_str) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4400, "Invalid client message");
    };

    match message_type {
        "connection_init" => initialize_connection(&message, sink, state).await,
        "ping" => Some(ws::Message::Text(
            json!({"type": "pong"}).to_string().into(),
        )),
        "pong" => None,
        "subscribe" => {
            let refusal_outcome = state.borrow().gateway.refusal_outcome;
            forward_subscribe_contained(message, state)
                .await
                .map(|reply| mark_subscribe_refusal(reply, refusal_outcome))
        }
        "complete" => forward_complete(message, state).await,
        _ => state
            .borrow_mut()
            .terminate_with_public_close(4400, "Invalid client message"),
    }
}

async fn initialize_connection(
    message: &Value,
    external_sink: PublicWsSink,
    state: SharedConnectionState,
) -> Option<ws::Message> {
    if state.borrow().phase != ConnectionPhase::WaitingForInit {
        return state
            .borrow_mut()
            .terminate_with_public_close(4429, "Too many initialisation requests");
    }
    let Some(authorization) = connection_init_authorization(message) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Invalid bearer credential");
    };
    let Some(token) = crate::server::strict_bearer_token(authorization) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Invalid bearer credential");
    };
    let gateway = state.borrow().gateway.clone();
    // The recorded generation is the one whose keys verified this bearer, so
    // a key-set refresh racing the handshake cannot leave the socket
    // unwatched.
    let (principal, verification_generation) = match gateway
        .authentication
        .authenticate_bearer_with_generation(token)
    {
        Ok(verified) => verified,
        Err(_) => {
            return state
                .borrow_mut()
                .terminate_with_public_close(4401, "Invalid bearer credential");
        }
    };
    let Some(expires_at) = principal.expires_at() else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Bearer credential has no usable expiry");
    };
    let now = match gateway.authentication.current_time() {
        Ok(now) => now,
        Err(_) => {
            return state
                .borrow_mut()
                .terminate_with_public_close(1011, "Authentication service unavailable");
        }
    };
    if expires_at <= now {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Bearer credential expired");
    }
    // Only now is the connection charged against the authenticated budget.
    // Replacing the permit releases its pre-authentication slot.
    let Some(permit) = gateway.try_reserve_connection() else {
        gateway.metrics.websocket_rejected();
        return state
            .borrow_mut()
            .terminate_with_public_close(1013, "Too many connections");
    };
    let authority = ConnectionAuthority::from_principal(token, &principal, verification_generation);
    let authority_watch = authority
        .as_ref()
        .map(|authority| gateway.subscribe_authority_watch_for(authority));
    {
        let mut state = state.borrow_mut();
        state.permit = Some(permit);
        state.phase = ConnectionPhase::Connecting;
        state.authority = authority;
        state.public_sink = Some(external_sink.clone());
        state.recovery.bearer = Some(token.to_owned());
        state.last_activity = Instant::now();
    }
    if let Some(authority_watch) = authority_watch {
        spawn_authority_watch(
            Rc::downgrade(&state),
            external_sink.clone(),
            authority_watch,
        );
    }
    spawn_idle_watchdog(
        Rc::downgrade(&state),
        external_sink.clone(),
        gateway.config.idle_timeout,
        gateway.config.effective_ping_interval(),
    );
    spawn_expiry(
        Rc::downgrade(&state),
        external_sink.clone(),
        expires_at,
        now,
    );

    if connect_internal(&gateway, token, external_sink, state.clone())
        .await
        .is_err()
    {
        return state
            .borrow_mut()
            .terminate_with_public_close(1011, "Subscription transport unavailable");
    }
    None
}

fn connection_init_authorization(message: &Value) -> Option<&str> {
    let payload = message.get("payload")?.as_object()?;
    let headers = payload
        .get("headers")
        .and_then(Value::as_object)
        .unwrap_or(payload);
    let mut values = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .map(|(_, value)| value.as_str());
    let value = values.next()??;
    values.next().is_none().then_some(value)
}

/// Why the gateway refuses a `subscribe` payload itself, as an error message
/// and code.
type OperationRefusal = (&'static str, &'static str);

const AMBIGUOUS_OPERATION: OperationRefusal = (
    "An explicit, unambiguous GraphQL operation is required",
    "GRAPHQL_VALIDATION_FAILED",
);

// Select using the executable AST, never textual prefixes: operationName may
// select a query from a document that also contains a subscription or fragments.
fn selected_subscription(
    message: &Value,
    document_limits: DocumentLimits,
    schema: Option<&DocumentSchema>,
) -> Result<bool, OperationRefusal> {
    use hive_router::graphql_tools::parser::query::{Definition, OperationDefinition};

    let payload = message.get("payload").ok_or(AMBIGUOUS_OPERATION)?;
    let query = payload
        .get("query")
        .and_then(Value::as_str)
        .ok_or(AMBIGUOUS_OPERATION)?;
    let name = match payload.get("operationName") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str().ok_or(AMBIGUOUS_OPERATION)?),
    };
    // Hive's own parser, so the gateway and Hive accept the same documents
    // under the same syntax nesting limit.
    let document = hive_router::graphql_tools::parser::parse_query::<String>(query)
        .map_err(|_| AMBIGUOUS_OPERATION)?
        .into_static();
    document_limits
        .check(&document, name, schema)
        .map_err(|refused| (refused.message(), refused.code()))?;
    let mut operations = document
        .definitions
        .iter()
        .filter_map(|definition| match definition {
            Definition::Operation(operation) => Some(operation),
            Definition::Fragment(_) => None,
        })
        .filter(|operation| is_selected(operation, name));
    let operation = operations.next().ok_or(AMBIGUOUS_OPERATION)?;
    if operations.next().is_some() {
        return Err(AMBIGUOUS_OPERATION);
    }
    Ok(matches!(operation, OperationDefinition::Subscription(_)))
}

/// One frame from the private Hive endpoint.
///
/// `next` frames keep their GraphQL `payload` as raw UTF-8 [`Bytes`] so large
/// results are never inflated into a `serde_json::Value` tree. Non-`next`
/// frames (`error`, `complete`, `connection_ack`, `pong`) are small control
/// messages parsed once into JSON.
enum BridgeFrame {
    Next {
        internal_id: String,
        payload: hive_router::ntex::util::Bytes,
        _queued: Option<QueuedBytesGuard>,
    },
    Message {
        message: Value,
        raw_bytes: usize,
        _queued: Option<QueuedBytesGuard>,
    },
    OversizedResult {
        internal_id: Option<String>,
    },
    Control(ws::Frame),
}

impl BridgeFrame {
    /// Unparseable text is dropped here, exactly as the public translation
    /// would drop it later. Any result whose payload exceeds `max_result_bytes`
    /// is turned into [`Self::OversizedResult`] immediately so its buffer is
    /// released and only that operation fails.
    fn parse(frame: InternalFrame, max_result_bytes: usize) -> Option<Self> {
        match frame {
            InternalFrame::OversizedText { prefix } => Some(Self::OversizedResult {
                internal_id: extract_prefix_id(&prefix),
            }),
            InternalFrame::Frame(ws::Frame::Text(bytes)) => match scan_envelope(&bytes) {
                Some(ParsedEnvelope::Next(envelope)) => {
                    if envelope.payload_range.len() > max_result_bytes {
                        return Some(Self::OversizedResult {
                            internal_id: Some(envelope.internal_id),
                        });
                    }
                    let payload = bytes.slice(envelope.payload_range);
                    Some(Self::Next {
                        internal_id: envelope.internal_id,
                        payload,
                        _queued: None,
                    })
                }
                Some(ParsedEnvelope::Other { internal_id }) => {
                    if bytes.len() > max_result_bytes {
                        return Some(Self::OversizedResult { internal_id });
                    }
                    let raw_bytes = bytes.len();
                    serde_json::from_slice(&bytes)
                        .inspect_err(|_| {
                            tracing::warn!("private subscription endpoint sent malformed JSON")
                        })
                        .ok()
                        .map(|message| Self::Message {
                            message,
                            raw_bytes,
                            _queued: None,
                        })
                }
                None => {
                    tracing::warn!("private subscription endpoint sent malformed JSON");
                    None
                }
            },
            InternalFrame::Frame(frame) => Some(Self::Control(frame)),
        }
    }

    fn internal_id(&self) -> Option<&str> {
        match self {
            Self::Next { internal_id, .. } => Some(internal_id.as_str()),
            Self::Message { message, .. } => message.get("id").and_then(Value::as_str),
            Self::OversizedResult { internal_id } => internal_id.as_deref(),
            Self::Control(_) => None,
        }
    }

    fn byte_len(&self, public_id_json_len: usize) -> usize {
        match self {
            Self::Next { payload, .. } => payload
                .len()
                .saturating_add(public_id_json_len)
                .saturating_add(48),
            Self::Message { raw_bytes, .. } => {
                message_frame_bytes(*raw_bytes, self.internal_id(), public_id_json_len)
            }
            Self::OversizedResult { .. } | Self::Control(_) => 0,
        }
    }

    fn set_guard(&mut self, guard: QueuedBytesGuard) {
        match self {
            Self::Next { _queued, .. } | Self::Message { _queued, .. } => {
                *_queued = Some(guard);
            }
            Self::OversizedResult { .. } | Self::Control(_) => {}
        }
    }
}

fn enqueue_subscription_frame(
    tx: &hive_router::tokio::sync::mpsc::Sender<BridgeFrame>,
    frame: InternalFrame,
    external_sink: Option<&PublicWsSink>,
    state: &SharedConnectionState,
) -> Option<BridgeFrame> {
    let (max_result_bytes, text_limit_bytes) = {
        let state = state.borrow();
        (
            state.gateway.max_result_bytes(),
            state.gateway.connection_result_text_limit_bytes(),
        )
    };
    let mut frame = BridgeFrame::parse(frame, max_result_bytes)?;
    let id = frame.internal_id().map(str::to_owned);
    let mut state = state.borrow_mut();
    if let Some(id) = id.as_deref()
        && state
            .pending_early_reply
            .as_ref()
            .is_some_and(|(pending_id, _)| pending_id == id)
        && let Some((_, tx)) = state.pending_early_reply.take()
    {
        let _ = tx.send(());
    }
    let queue_bytes = state.queue_bytes.clone();
    let reserved_complete_bytes = state.reserved_complete_bytes;
    let refusal_outcome = state.gateway.refusal_outcome;
    let public_id_json_len = id
        .as_deref()
        .and_then(|id| state.public_id_for_internal(id))
        .map_or(0, json_string_encoded_len);
    let Some(operation) = id.as_deref().and_then(|id| {
        state
            .operation_by_internal_id_mut(id)
            .filter(|operation| operation.subscription)
    }) else {
        return Some(frame);
    };
    if operation.lost || operation.oversized_queued {
        return None;
    }
    if matches!(frame, BridgeFrame::OversizedResult { .. }) {
        // Queue the refusal behind any earlier valid events for this
        // subscription so they deliver in order before the terminal
        // RESPONSE_TOO_LARGE error. If the queue is already full, return it
        // inline so the terminal refusal is sent immediately.
        operation.oversized_queued = true;
        return match tx.try_send(frame) {
            Ok(()) => None,
            Err(hive_router::tokio::sync::mpsc::error::TrySendError::Full(frame)) => Some(frame),
            Err(hive_router::tokio::sync::mpsc::error::TrySendError::Closed(_)) => None,
        };
    }
    if let BridgeFrame::Next {
        internal_id,
        payload,
        ..
    } = &frame
        && let Some(mut message) = restore_document_refusal_message(internal_id, payload)
    {
        // A subscription `next` frame carrying the router's own document
        // refusal is sent as a restored `error` frame (and marked when
        // `refusal_outcome` is enabled). Restore and mark it before charging
        // so the queued byte reservation matches the final serialized frame
        // size.
        if refusal_outcome {
            crate::outcome::mark_refused_frame(&mut message);
        }
        let raw_bytes = message.to_string().len();
        frame = BridgeFrame::Message {
            message,
            raw_bytes,
            _queued: None,
        };
    } else if let BridgeFrame::Message {
        message, raw_bytes, ..
    } = &mut frame
    {
        if refusal_outcome && message.get("type").and_then(Value::as_str) == Some("error") {
            // Apply any `outcome: "refused"` markers before charging so the
            // queued byte reservation matches the final serialized frame size.
            // `public_server_message` runs the same idempotent check on drain.
            crate::outcome::mark_hive_websocket_refusal(message);
        }
        // `public_server_message` sends `message.to_string()`, which can
        // differ from the raw wire length when the engine emits non-canonical
        // JSON (for example scientific-notation numbers).
        *raw_bytes = message.to_string().len();
    }
    let unsent = external_sink
        .map_or(0, PublicWsSink::unsent_bytes)
        .saturating_add(reserved_complete_bytes);
    let Some(guard) =
        queue_bytes.try_reserve(frame.byte_len(public_id_json_len), unsent, text_limit_bytes)
    else {
        operation.lost = true;
        state
            .local_loss
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        return None;
    };
    frame.set_guard(guard);
    if matches!(
        tx.try_send(frame),
        Err(hive_router::tokio::sync::mpsc::error::TrySendError::Full(_))
    ) {
        operation.lost = true;
        state
            .local_loss
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }
    None
}

/// Client settings of the private loopback socket to the engine.
fn internal_client_config(
    address: SocketAddr,
    max_frame_bytes: usize,
    handshake_timeout: Duration,
    headers: [(&str, &str); 3],
) -> Result<ntex_ws::WsClientConfig, ()> {
    let mut config = ntex_ws::WsClientConfig::new()
        .set_address(address)
        .set_max_frame_size(max_frame_bytes)
        .set_max_message_size(max_frame_bytes)
        .set_handshake_timeout(handshake_timeout)
        .set_protocols([GRAPHQL_TRANSPORT_WS])
        .map_err(|_| ())?;
    for (name, value) in headers {
        config = config.set_header(name, value).map_err(|_| ())?;
    }
    Ok(config)
}

fn response_too_large_subscription_error(id: &str) -> Value {
    json!({
        "id": id,
        "type": "error",
        "payload": [{
            "message": RESPONSE_TOO_LARGE_MESSAGE,
            "extensions": {"code": RESPONSE_TOO_LARGE_CODE}
        }]
    })
}

fn operation_result_error_next(id: &str, message: &str, code: &str) -> Value {
    json!({
        "id": id,
        "type": "next",
        "payload": {
            "errors": [{
                "message": message,
                "extensions": {"code": code}
            }]
        }
    })
}

/// Closes a stalled public socket that reached the hard per-connection byte
/// budget by encoding a non-blocking WebSocket `Close` frame (`1008`,
/// `"Response buffer exceeded"`) into the reserved [`CLOSE_FRAME_HEADROOM`]
/// bytes and scheduling a forced transport teardown if the peer never reads.
async fn close_stalled_connection(sink: &PublicWsSink, state: &SharedConnectionState) {
    let metrics = {
        let mut state = state.borrow_mut();
        state.terminate_and_close_internal();
        state.gateway.metrics.clone()
    };
    send_best_effort(
        sink,
        close_message(STALLED_CLIENT_CLOSE_CODE, STALLED_CLIENT_CLOSE_REASON),
        &metrics,
    )
    .await;
    let io = sink.io().clone();
    rt::spawn(async move {
        hive_router::tokio::select! {
            _ = hive_router::tokio::time::sleep(CLOSE_HANDSHAKE_GRACE) => {
                io.terminate();
            }
            _ = io.on_disconnect() => {}
        }
    });
}

/// Sends a small protocol/error/completion frame on `sink` while keeping the
/// unsent write buffer within the connection's text buffer limit (reserving
/// [`CLOSE_FRAME_HEADROOM`] for a close frame). If a stalled peer has already
/// filled the socket to the budget, closes the connection with code `1008`
/// instead of growing the buffer further.
async fn send_bounded_control_or_terminate(
    sink: &PublicWsSink,
    state: &SharedConnectionState,
    text: String,
) -> bool {
    let (text_limit_bytes, reserved_complete_bytes) = {
        let state = state.borrow();
        (
            state.gateway.connection_result_text_limit_bytes(),
            state.reserved_complete_bytes,
        )
    };
    if sink
        .unsent_bytes()
        .saturating_add(reserved_complete_bytes)
        .saturating_add(text.len())
        .saturating_add(16)
        > text_limit_bytes
    {
        close_stalled_connection(sink, state).await;
        return false;
    }
    if sink.send(ws::Message::Text(text.into())).await.is_err() {
        state.borrow_mut().terminate_and_close_internal();
        return false;
    }
    true
}

/// Refuses one operation whose engine result exceeded the configured
/// `subscriptions.maxResultBytes` bound without resetting the private transport
/// or affecting sibling operations.
async fn handle_oversized_result(
    internal_id: Option<&str>,
    internal_sink: &ws::WsSink,
    external_sink: &PublicWsSink,
    state: &SharedConnectionState,
) {
    let Some(internal_id) = internal_id else {
        tracing::warn!("private subscription endpoint sent an oversized frame without an id");
        return;
    };
    let target = {
        let mut state = state.borrow_mut();
        if state
            .pending_early_reply
            .as_ref()
            .is_some_and(|(pending_id, _)| pending_id == internal_id)
            && let Some((_, tx)) = state.pending_early_reply.take()
        {
            let _ = tx.send(());
        }
        let Some(public_id) = state.public_id_for_internal(internal_id).map(str::to_owned) else {
            return;
        };
        let is_subscription = state
            .operations
            .get(&public_id)
            .is_some_and(|operation| operation.subscription);
        state.remove_operation(&public_id);
        let metrics = state.gateway.metrics.clone();
        metrics.graphql_error();
        (public_id, is_subscription, metrics)
    };
    let (public_id, is_subscription, metrics) = target;
    if is_subscription {
        send_bounded_control_or_terminate(
            external_sink,
            state,
            response_too_large_subscription_error(&public_id).to_string(),
        )
        .await;
        let complete = json!({"id": internal_id, "type": "complete"});
        send_best_effort(
            internal_sink,
            ws::Message::Text(complete.to_string().into()),
            &metrics,
        )
        .await;
    } else {
        let next = operation_result_error_next(
            &public_id,
            RESPONSE_TOO_LARGE_MESSAGE,
            RESPONSE_TOO_LARGE_CODE,
        )
        .to_string();
        if send_bounded_control_or_terminate(external_sink, state, next).await {
            let complete = json!({"id": public_id, "type": "complete"}).to_string();
            send_bounded_control_or_terminate(external_sink, state, complete).await;
        }
    }
}

/// Refuses one one-shot result when buffering it would exceed the connection's
/// result buffer budget (`max_result_bytes + 64 KiB`).
async fn handle_one_shot_buffer_exceeded(
    internal_id: &str,
    external_sink: &PublicWsSink,
    state: &SharedConnectionState,
) {
    let public_id = {
        let mut state = state.borrow_mut();
        let Some(public_id) = state.public_id_for_internal(internal_id).map(str::to_owned) else {
            return;
        };
        state.remove_operation(&public_id);
        state.gateway.metrics.graphql_error();
        public_id
    };
    let next = operation_result_error_next(
        &public_id,
        RESPONSE_BUFFER_EXCEEDED_MESSAGE,
        RESPONSE_BUFFER_EXCEEDED_CODE,
    )
    .to_string();
    if send_bounded_control_or_terminate(external_sink, state, next).await {
        let complete = json!({"id": public_id, "type": "complete"}).to_string();
        send_bounded_control_or_terminate(external_sink, state, complete).await;
    }
}

/// Returns the JSON-escaped UTF-8 byte length of `value` (including quotes).
fn json_string_encoded_len(value: &str) -> usize {
    serde_json::to_string(value).map_or(value.len().saturating_add(2), |encoded| encoded.len())
}

/// Returns the budgeted wire size of a queued non-`next` subscription message
/// (`error` or `complete`), replacing the private internal ID length with the
/// JSON-escaped client-visible ID length and including the 16-byte WebSocket
/// frame-header margin checked at send time.
fn message_frame_bytes(
    raw_bytes: usize,
    internal_id: Option<&str>,
    public_id_json_len: usize,
) -> usize {
    let internal_id_json_len = internal_id.map_or(0, json_string_encoded_len);
    raw_bytes
        .saturating_sub(internal_id_json_len)
        .saturating_add(public_id_json_len)
        .saturating_add(16)
}

/// Returns the JSON-escaped byte length of `id` (including surrounding quotes)
/// and the budget bytes to reserve for the trailing `{"id":…,"type":"complete"}`
/// frame sent through [`send_bounded_control_or_terminate`].
fn one_shot_complete_reserve(public_id: &str) -> (usize, usize) {
    let json_id_len = json_string_encoded_len(public_id);
    // `{"id":` (6) + `,"type":"complete"}` (19) = 25 bytes, plus the 16-byte
    // frame-header margin checked by `send_bounded_control_or_terminate`.
    let complete_reserve = json_id_len.saturating_add(25).saturating_add(16);
    (json_id_len, complete_reserve)
}

/// Forwards a one-shot `next` frame if both it and its trailing `complete`
/// frame fit inside the connection's shared result buffer budget (accounting
/// for any trailing `complete` reserves already held by earlier admitted
/// one-shots), refusing it with `RESPONSE_BUFFER_EXCEEDED` otherwise so an
/// admitted one-shot never trips the stalled-client `Close(1008)` cutoff on
/// its own `complete`.
async fn forward_one_shot_next(
    internal_id: &str,
    payload: hive_router::ntex::util::Bytes,
    sink: &PublicWsSink,
    state: &SharedConnectionState,
    text_limit_bytes: usize,
) {
    let (queued_bytes, reserved_complete_bytes, json_id_len, complete_reserve) = {
        let state = state.borrow();
        let public_id = state
            .public_id_for_internal(internal_id)
            .unwrap_or(internal_id);
        let (json_id_len, complete_reserve) = one_shot_complete_reserve(public_id);
        (
            state.queue_bytes.get(),
            state.reserved_complete_bytes,
            json_id_len,
            complete_reserve,
        )
    };
    // `{"id":,"type":"next","payload":}` (31) + up to 10-byte WS header <= 48.
    let frame_bytes = payload
        .len()
        .saturating_add(json_id_len)
        .saturating_add(48)
        .saturating_add(complete_reserve);
    let unsent = sink.unsent_bytes();
    let over_budget = unsent
        .saturating_add(queued_bytes)
        .saturating_add(reserved_complete_bytes)
        .saturating_add(frame_bytes)
        > text_limit_bytes;
    if over_budget {
        drop(payload);
        handle_one_shot_buffer_exceeded(internal_id, sink, state).await;
    } else if let Some(text) = public_next_message(internal_id, &payload, state) {
        drop(payload);
        let (queued_bytes, reserved_complete_bytes) = {
            let state = state.borrow();
            (state.queue_bytes.get(), state.reserved_complete_bytes)
        };
        if sink
            .unsent_bytes()
            .saturating_add(queued_bytes)
            .saturating_add(reserved_complete_bytes)
            .saturating_add(text.len())
            .saturating_add(16)
            .saturating_add(complete_reserve)
            > text_limit_bytes
        {
            handle_one_shot_buffer_exceeded(internal_id, sink, state).await;
        } else {
            state
                .borrow_mut()
                .hold_complete_reserve(internal_id, complete_reserve);
            if sink.send(ws::Message::Text(text.into())).await.is_err() {
                state.borrow_mut().terminate_and_close_internal();
            }
        }
    }
}

async fn connect_internal(
    gateway: &Arc<SubscriptionGateway>,
    token: &str,
    external_sink: PublicWsSink,
    state: SharedConnectionState,
) -> Result<(), ()> {
    let (connection_token, connection_continuity, _pending_guard) =
        gateway.internal.register_connection()?;
    let internal_frame_max_bytes = gateway.internal_frame_max_bytes();
    let text_limit_bytes = gateway.connection_result_text_limit_bytes();
    let client_config = internal_client_config(
        gateway.connect_address,
        internal_frame_max_bytes,
        gateway.config.connection_init_timeout,
        [
            (
                INTERNAL_SUBSCRIPTION_HEADER,
                gateway.internal.secret.as_str(),
            ),
            (
                INTERNAL_SUBSCRIPTION_CONNECTION_HEADER,
                connection_token.as_str(),
            ),
            ("authorization", format!("Bearer {token}").as_str()),
        ],
    )?;
    let connection = ntex_ws::WsClient::new(
        gateway.internal_url.as_str(),
        SharedCfg::new("graphql-orm-router-bridge").add(client_config),
    )
    .connect()
    .await
    .map_err(|_| ())?;
    let internal_sink = connection.sink();
    let (internal_io, _, _) = connection.into_inner();
    // The public connection may have ended during the connect, when there was
    // no private sink for its termination to close. Nothing below awaits before
    // the sink is stored, so a later termination finds it.
    if state.borrow().phase == ConnectionPhase::Closed {
        send_best_effort(
            &internal_sink,
            close_message(1000, "Client disconnected"),
            &gateway.metrics,
        )
        .await;
        return Err(());
    }
    // ntex's receiver() uses an unbounded queue. Keep the bridge bounded by
    // both frame count and the per-connection byte budget, attributing drops
    // to the subscription named by the dropped frame.
    let (tx, receiver) = hive_router::tokio::sync::mpsc::channel(gateway.bridge_queue_capacity());
    let (internal_closed_tx, internal_closed_rx) = hive_router::tokio::sync::watch::channel(false);
    let bridge_state = state.clone();
    let bridge_external = external_sink.clone();
    let bridge_internal_sink = internal_sink.clone();
    rt::spawn(async move {
        let internal_codec = InternalWsCodec::new(internal_frame_max_bytes);
        let service = fn_service(move |item: DispatchItem<InternalWsCodec>| {
            let state = bridge_state.clone();
            let sink = bridge_external.clone();
            let internal_sink = bridge_internal_sink.clone();
            let queued = match item {
                DispatchItem::Item(frame) => {
                    Ok(enqueue_subscription_frame(&tx, frame, Some(&sink), &state))
                }
                // A clean disconnect is not an error.
                DispatchItem::Control(_) | DispatchItem::Stop(Reason::Io(None)) => Ok(None),
                DispatchItem::Stop(Reason::Service) => Ok(None),
                DispatchItem::Stop(Reason::KeepAlive) => Err(ntex_ws::error::WsError::KeepAlive),
                DispatchItem::Stop(Reason::ReadTimeout) => {
                    Err(ntex_ws::error::WsError::ReadTimeout)
                }
                DispatchItem::Stop(Reason::WriteTimeout) => {
                    Err(ntex_ws::error::WsError::WriteTimeout)
                }
                DispatchItem::Stop(Reason::Decoder(error) | Reason::Encoder(error)) => {
                    Err(ntex_ws::error::WsError::Protocol(error))
                }
                DispatchItem::Stop(Reason::Io(error)) => {
                    Err(ntex_ws::error::WsError::Disconnected(error))
                }
            };
            async move {
                let queued = queued?;
                // One-shot results, oversized refusals, and connection
                // controls never enter the lossy subscription queue, even
                // when it is saturated.
                match queued {
                    Some(BridgeFrame::OversizedResult { internal_id }) => {
                        handle_oversized_result(
                            internal_id.as_deref(),
                            &internal_sink,
                            &sink,
                            &state,
                        )
                        .await;
                    }
                    Some(BridgeFrame::Next {
                        internal_id,
                        payload,
                        ..
                    }) => {
                        forward_one_shot_next(
                            &internal_id,
                            payload,
                            &sink,
                            &state,
                            text_limit_bytes,
                        )
                        .await;
                    }
                    Some(BridgeFrame::Message { message, .. }) => {
                        if let Some(text) = public_server_message(message, &state) {
                            send_bounded_control_or_terminate(&sink, &state, text).await;
                        }
                    }
                    Some(BridgeFrame::Control(ws::Frame::Ping(bytes))) => {
                        return Ok::<_, ntex_ws::error::WsError<()>>(Some(ws::Message::Pong(
                            bytes,
                        )));
                    }
                    Some(BridgeFrame::Control(ws::Frame::Close(reason))) => {
                        state.borrow_mut().terminate_and_close_internal();
                        let metrics = state.borrow().gateway.metrics.clone();
                        send_best_effort(&sink, ws::Message::Close(reason), &metrics).await;
                    }
                    Some(BridgeFrame::Control(
                        ws::Frame::Binary(_) | ws::Frame::Continuation(_),
                    )) => {
                        state.borrow_mut().terminate_and_close_internal();
                        let metrics = state.borrow().gateway.metrics.clone();
                        send_best_effort(
                            &sink,
                            close_message(1011, "Subscription transport unavailable"),
                            &metrics,
                        )
                        .await;
                    }
                    _ => {}
                }
                Ok::<_, ntex_ws::error::WsError<()>>(None)
            }
        });
        let ended = Dispatcher::new(
            internal_io.seal(),
            internal_codec,
            Pipeline::new((), service),
        )
        .await;
        internal_closed_tx.send_replace(true);
        // The bridge's own state handling already terminated the connection;
        // record only that the private transport ended abnormally.
        if ended.is_err() {
            tracing::debug!("private subscription bridge ended with a transport error");
        }
    });
    {
        let mut state = state.borrow_mut();
        state.internal_sink = Some(internal_sink.clone());
        state.connection_continuity = Some(connection_continuity);
        state.internal_closed = Some(internal_closed_rx);
    }
    let init = json!({
        "type": "connection_init",
        "payload": {
            "authorization": format!("Bearer {token}"),
            INTERNAL_SUBSCRIPTION_HEADER: gateway.internal.secret,
        }
    });
    internal_sink
        .send(ws::Message::Text(init.to_string().into()))
        .await
        .map_err(|_| ())?;
    spawn_connection_task(
        "WebSocket message forwarding",
        Rc::downgrade(&state),
        external_sink.clone(),
        forward_internal_messages(receiver, internal_sink, external_sink, state),
    );
    Ok(())
}

async fn forward_internal_messages(
    mut receiver: hive_router::tokio::sync::mpsc::Receiver<BridgeFrame>,
    internal_sink: ws::WsSink,
    external_sink: PublicWsSink,
    state: SharedConnectionState,
) {
    enum ForwardEnd {
        InternalFailure,
        ExternalFailure,
        InternalClose(Option<ws::CloseReason>),
    }

    let mut end = ForwardEnd::InternalFailure;
    let text_limit_bytes = state.borrow().gateway.connection_result_text_limit_bytes();
    // Only subscription messages enter this queue; connection controls and
    // oversized one-shot refusals are answered inline by the bridge service.
    // The control arms stay exhaustive.
    loop {
        let frame = hive_router::tokio::select! {
            biased;
            frame = receiver.recv() => frame,
            () = hive_router::tokio::time::sleep(VANISHED_OPERATION_CHECK) => {
                answer_vanished_operations(&internal_sink, &external_sink, &state).await;
                continue;
            }
        };
        let Some(frame) = frame else {
            break;
        };
        match frame {
            BridgeFrame::Next {
                internal_id,
                payload,
                _queued,
            } => {
                drop(_queued);
                let (queued_bytes, reserved_complete_bytes, json_id_len) = {
                    let state = state.borrow();
                    let id_len = state.public_id_for_internal(&internal_id).map_or_else(
                        || json_string_encoded_len(&internal_id),
                        json_string_encoded_len,
                    );
                    (
                        state.queue_bytes.get(),
                        state.reserved_complete_bytes,
                        id_len,
                    )
                };
                let frame_bytes = payload.len().saturating_add(json_id_len).saturating_add(48);
                let over_budget = external_sink
                    .unsent_bytes()
                    .saturating_add(queued_bytes)
                    .saturating_add(reserved_complete_bytes)
                    .saturating_add(frame_bytes)
                    > text_limit_bytes;
                if over_budget {
                    state.borrow_mut().lose_connection_subscriptions();
                }
                let Some(text) = public_next_message(&internal_id, &payload, &state) else {
                    continue;
                };
                drop(payload);
                if external_sink
                    .unsent_bytes()
                    .saturating_add(state.borrow().reserved_complete_bytes)
                    .saturating_add(text.len())
                    .saturating_add(16)
                    > text_limit_bytes
                {
                    end = ForwardEnd::ExternalFailure;
                    close_stalled_connection(&external_sink, &state).await;
                    break;
                }
                if external_sink
                    .send(ws::Message::Text(text.into()))
                    .await
                    .is_err()
                {
                    end = ForwardEnd::ExternalFailure;
                    break;
                }
            }
            BridgeFrame::Message {
                message,
                raw_bytes,
                _queued,
            } => {
                if !forward_queued_message(
                    message,
                    raw_bytes,
                    _queued,
                    &external_sink,
                    &state,
                    text_limit_bytes,
                )
                .await
                {
                    end = ForwardEnd::ExternalFailure;
                    break;
                }
            }
            BridgeFrame::OversizedResult { internal_id } => {
                handle_oversized_result(
                    internal_id.as_deref(),
                    &internal_sink,
                    &external_sink,
                    &state,
                )
                .await;
            }
            BridgeFrame::Control(ws::Frame::Ping(bytes)) => {
                if internal_sink.send(ws::Message::Pong(bytes)).await.is_err() {
                    break;
                }
            }
            BridgeFrame::Control(ws::Frame::Pong(_) | ws::Frame::Text(_)) => {}
            BridgeFrame::Control(ws::Frame::Close(reason)) => {
                end = ForwardEnd::InternalClose(reason);
                break;
            }
            BridgeFrame::Control(ws::Frame::Binary(_) | ws::Frame::Continuation(_)) => break,
        }
    }
    if matches!(end, ForwardEnd::InternalFailure)
        && replace_private_connection(&external_sink, &state).await
    {
        return;
    }
    let termination = state.borrow_mut().terminate();
    if !termination.first {
        return;
    }
    let metrics = state.borrow().gateway.metrics.clone();
    match end {
        ForwardEnd::InternalClose(reason) => {
            send_best_effort(&external_sink, ws::Message::Close(reason), &metrics).await;
        }
        ForwardEnd::InternalFailure => {
            abandon_private_connection(termination.internal_sink, &metrics).await;
            send_best_effort(
                &external_sink,
                close_message(1011, "Subscription transport unavailable"),
                &metrics,
            )
            .await;
        }
        ForwardEnd::ExternalFailure => {
            if let Some(internal) = termination.internal_sink {
                send_best_effort(
                    &internal,
                    close_message(1000, "Client disconnected"),
                    &metrics,
                )
                .await;
            }
        }
    }
}

/// Forwards one dequeued non-`next` subscription message (`error` or `complete`)
/// to the public WebSocket sink while honoring the connection result budget and
/// any held one-shot `complete` reserves.
async fn forward_queued_message(
    message: Value,
    raw_bytes: usize,
    _queued: Option<QueuedBytesGuard>,
    external_sink: &PublicWsSink,
    state: &SharedConnectionState,
    text_limit_bytes: usize,
) -> bool {
    drop(_queued);
    let (queued_bytes, reserved_complete_bytes, frame_bytes) = {
        let state = state.borrow();
        let internal_id = message.get("id").and_then(Value::as_str);
        let public_id_json_len = internal_id
            .and_then(|id| state.public_id_for_internal(id))
            .map_or_else(
                || internal_id.map_or(0, json_string_encoded_len),
                json_string_encoded_len,
            );
        (
            state.queue_bytes.get(),
            state.reserved_complete_bytes,
            message_frame_bytes(raw_bytes, internal_id, public_id_json_len),
        )
    };
    let over_budget = external_sink
        .unsent_bytes()
        .saturating_add(queued_bytes)
        .saturating_add(reserved_complete_bytes)
        .saturating_add(frame_bytes)
        > text_limit_bytes;
    if over_budget {
        state.borrow_mut().lose_connection_subscriptions();
    }
    let Some(text) = public_server_message(message, state) else {
        return true;
    };
    if external_sink
        .unsent_bytes()
        .saturating_add(state.borrow().reserved_complete_bytes)
        .saturating_add(text.len())
        .saturating_add(16)
        > text_limit_bytes
    {
        close_stalled_connection(external_sink, state).await;
        return false;
    }
    external_sink
        .send(ws::Message::Text(text.into()))
        .await
        .is_ok()
}

/// Translates a `next` frame from its internal operation ID to its public ID
/// without parsing the raw `payload` JSON bytes.
fn public_next_message(
    internal_id: &str,
    payload: &[u8],
    state: &SharedConnectionState,
) -> Option<String> {
    let mut state = state.borrow_mut();
    let id = state.public_id_for_internal(internal_id)?.to_owned();
    if state.operation_lost(&state.operations[&id]) {
        if let Some(internal) = state.internal_sink.clone() {
            let complete = json!({"id": internal_id, "type": "complete"});
            let metrics = state.gateway.metrics.clone();
            rt::spawn(async move {
                send_best_effort(
                    &internal,
                    ws::Message::Text(complete.to_string().into()),
                    &metrics,
                )
                .await;
            });
        }
        state.remove_operation(&id);
        return Some(continuity_error(&id).to_string());
    }
    if let Some(text) = restored_document_refusal(internal_id, payload, &id, &mut state) {
        return Some(text);
    }
    let payload_str = std::str::from_utf8(payload).ok()?;
    let encoded_id = serde_json::to_string(&id).ok()?;
    let mut out = String::with_capacity(encoded_id.len() + payload_str.len() + 34);
    out.push_str(r#"{"id":"#);
    out.push_str(&encoded_id);
    out.push_str(r#","type":"next","payload":"#);
    out.push_str(payload_str);
    out.push('}');
    Some(out)
}

/// Largest `next` payload that can carry a refusal from the router's own parse
/// hook: one short error without data. Larger results keep the raw path.
const DOCUMENT_REFUSAL_PAYLOAD_MAX_BYTES: usize = 1024;

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Cheap byte pre-filter so ordinary small `next` events do not parse JSON in
/// [`restored_document_refusal`]. Every refusal restored by
/// [`crate::outcome::restore_document_refusal`] carries `"errors"` and one of
/// [`crate::document_limits::DocumentRefusal::CODES`].
///
/// Assumes canonical JSON serialization of ASCII keys and error codes (no
/// `\uXXXX` escapes of ASCII letters or underscores), which holds for Hive's
/// serializer. An escaped spelling skips the restore and falls back to
/// forwarding the `next` error frame and trailing `complete` unchanged.
fn may_be_document_refusal_payload(payload: &[u8]) -> bool {
    payload.len() <= DOCUMENT_REFUSAL_PAYLOAD_MAX_BYTES
        && contains_bytes(payload, br#""errors""#)
        && crate::document_limits::DocumentRefusal::CODES
            .iter()
            .any(|code| contains_bytes(payload, code.as_bytes()))
}

/// Parses and restores a `next` payload carrying a refusal from the router's
/// own parse hook into its `error` frame without mutating connection state.
fn restore_document_refusal_message(internal_id: &str, payload: &[u8]) -> Option<Value> {
    if !may_be_document_refusal_payload(payload) {
        return None;
    }
    let payload = serde_json::from_slice::<Value>(payload).ok()?;
    let mut message = json!({"id": internal_id, "type": "next", "payload": payload});
    if !crate::outcome::restore_document_refusal(&mut message) {
        return None;
    }
    Some(message)
}

/// Turns a `next` frame that carries a refusal from the router's own parse
/// hook back into an `error` frame, as [`public_server_message`] does, and ends
/// the operation; Hive's trailing `complete` then has no operation to name.
/// See [`crate::outcome::restore_document_refusal`].
fn restored_document_refusal(
    internal_id: &str,
    payload: &[u8],
    id: &str,
    state: &mut ConnectionState,
) -> Option<String> {
    let mut message = restore_document_refusal_message(internal_id, payload)?;
    state.remove_operation(id);
    if state.gateway.refusal_outcome {
        crate::outcome::mark_refused_frame(&mut message);
    }
    message["id"] = Value::String(id.to_owned());
    Some(message.to_string())
}

// Hive can emit complete after an error. Translate each bridge generation back to
// its public ID only while active: error is terminal, even if that ID is reused.
fn public_server_message(mut message: Value, state: &SharedConnectionState) -> Option<String> {
    let mut state = state.borrow_mut();
    let kind = message.get("type").and_then(Value::as_str);
    if recovery_message(kind, &mut state) {
        return None;
    }
    match kind {
        Some("connection_ack") => {
            if state.phase == ConnectionPhase::Connecting {
                state.phase = ConnectionPhase::Ready;
            }
        }
        Some(kind @ ("next" | "error" | "complete")) => {
            let (ended, failed) = (kind != "next", kind == "error");
            let internal_id = message.get("id")?.as_str()?;
            let id = state.public_id_for_internal(internal_id)?.to_owned();
            if state.operation_lost(&state.operations[&id]) {
                if let Some(internal) = state.internal_sink.clone() {
                    let complete = json!({"id": internal_id, "type": "complete"});
                    let metrics = state.gateway.metrics.clone();
                    rt::spawn(async move {
                        send_best_effort(
                            &internal,
                            ws::Message::Text(complete.to_string().into()),
                            &metrics,
                        )
                        .await;
                    });
                }
                state.remove_operation(&id);
                return Some(continuity_error(&id).to_string());
            }
            let document_refusal = crate::outcome::restore_document_refusal(&mut message);
            if document_refusal || ended {
                state.remove_operation(&id);
            }
            if state.gateway.refusal_outcome {
                if document_refusal {
                    crate::outcome::mark_refused_frame(&mut message);
                } else if failed {
                    crate::outcome::mark_hive_websocket_refusal(&mut message);
                }
            }
            message["id"] = Value::String(id);
        }
        _ => {}
    }
    Some(message.to_string())
}

async fn forward_subscribe(
    mut message: Value,
    state: SharedConnectionState,
) -> Option<ws::Message> {
    if state.borrow().phase != ConnectionPhase::Ready {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Connection is not acknowledged");
    }
    let Some(id) = message.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4400, "Subscription ID is required");
    };
    if id.is_empty() {
        return state
            .borrow_mut()
            .terminate_with_public_close(4400, "Subscription ID is required");
    }
    let pending_seq = {
        let mut state = state.borrow_mut();
        // Duplicate IDs are connection errors before any authority work,
        // including while an earlier subscribe for the same ID waits at the
        // per-connection gate.
        if state.operations.contains_key(&id) || state.pending_subscribes.contains_key(&id) {
            return state.terminate_with_public_close(4409, "Subscriber already exists");
        }
        let Some(seq) = state.next_pending_subscribe.checked_add(1) else {
            return state.terminate_with_public_close(1011, "Operation sequence exhausted");
        };
        state.next_pending_subscribe = seq;
        state.pending_subscribes.insert(id.clone(), seq);
        seq
    };
    struct PendingSubscribeReservation {
        state: SharedConnectionState,
        id: String,
        seq: u64,
    }
    impl Drop for PendingSubscribeReservation {
        fn drop(&mut self) {
            let mut state = self.state.borrow_mut();
            if state.pending_subscribes.get(&self.id) == Some(&self.seq) {
                state.pending_subscribes.remove(&self.id);
            }
        }
    }
    let reservation = PendingSubscribeReservation {
        state: state.clone(),
        id: id.clone(),
        seq: pending_seq,
    };
    match enforce_authority(&state).await {
        AuthorityCheck::Unavailable => {
            if state.borrow().pending_subscribes.get(&id) != Some(&pending_seq) {
                return None;
            }
            return Some(ws::Message::Text(
                authority_unavailable_error(&id).to_string().into(),
            ));
        }
        AuthorityCheck::InvalidCredential => {
            return None;
        }
        AuthorityCheck::Unchanged | AuthorityCheck::ScopesChanged => {}
    }
    // Serialize subscribe handoffs on one private WebSocket so each subscribe
    // frame pairs 1-to-1 with its out-of-band continuity binding in Hive's
    // `on_graphql_params` hook without adding any bytes to the WebSocket frame.
    let subscribe_gate = state.borrow().subscribe_gate.clone();
    let _subscribe_guard = subscribe_gate.lock().await;
    let (internal_id, continuity_id) = {
        let mut state = state.borrow_mut();
        if state.phase != ConnectionPhase::Ready {
            return None;
        }
        // If `complete` arrived while this subscribe waited on authority or
        // the per-connection gate, cancel it without taking a slot or
        // forwarding anything to Hive.
        if state.pending_subscribes.get(&id) != Some(&pending_seq) {
            return None;
        }
        state.pending_subscribes.remove(&id);
        // Duplicate IDs are connection errors, regardless of the new payload.
        // No operation-scoped terminal error may leave the old generation live.
        if state.operations.contains_key(&id) {
            return state.terminate_with_public_close(4409, "Subscriber already exists");
        }
        if state.gateway.drain.is_stopping() {
            return Some(ws::Message::Text(
                json!({"id": id, "type": "error", "payload": [{
                    "message": "The router is shutting down",
                    "extensions": {"code": "ROUTER_SHUTTING_DOWN"}
                }]})
                .to_string()
                .into(),
            ));
        }
        if let Some(documents) = &state.gateway.persisted_documents
            && let Err(code) = documents.prepare_websocket_payload(&mut message)
        {
            return Some(ws::Message::Text(
                json!({"id": id, "type": "error", "payload": [{
                    "message": "Persisted document request refused", "extensions": {"code": code}
                }]})
                .to_string()
                .into(),
            ));
        }
        let graph = state.gateway.lifecycle.as_ref().map(|graph| graph.load());
        let schema = graph.as_ref().map(|active| &*active.graph.document_schema);
        let subscription =
            match selected_subscription(&message, state.gateway.document_limits, schema) {
                Ok(subscription) => subscription,
                Err((reason, code)) => {
                    return Some(ws::Message::Text(
                        json!({"id": id, "type": "error", "payload": [{
                            "message": reason,
                            "extensions": {"code": code}
                        }]})
                        .to_string()
                        .into(),
                    ));
                }
            };
        if state.operations.len() >= state.gateway.config.max_operations_per_connection {
            return Some(operation_limit_error(&id));
        }
        let (epoch, continuity) = if subscription {
            let Some(epoch) = state.gateway.internal.continuity.subscription_epoch() else {
                return Some(ws::Message::Text(continuity_error(&id).to_string().into()));
            };
            let handle = state
                .gateway
                .internal
                .continuity
                .register_operation(state.local_loss.clone());
            (epoch, Some(handle))
        } else {
            (0, None)
        };
        let continuity_id = continuity.as_ref().map(|handle| handle.id());
        let Some(next) = state.next_operation.checked_add(1) else {
            return state.terminate_with_public_close(1011, "Operation sequence exhausted");
        };
        state.next_operation = next;
        let internal_id = next.to_string();
        message["id"] = Value::String(internal_id.clone());
        state.insert_operation(
            id.clone(),
            Operation {
                internal_id: internal_id.clone(),
                epoch,
                subscription,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity,
                life: None,
            },
        );
        (internal_id, continuity_id)
    };
    drop(reservation);
    let persisted = state.borrow().gateway.persisted_documents.is_some();
    let internal_max_bytes = if persisted {
        crate::persisted::INTERNAL_FRAME_BYTES
    } else {
        state.borrow().gateway.config.max_client_message_bytes
    };
    // The codec counts the exact JSON bytes sent to Hive, excluding the frame
    // header and mask. Continuity attribution travels out of band so private
    // continuity metadata never reduces public frame or variable-projection
    // budgets.
    let encoded = encode_operation_variables(&mut message, internal_max_bytes, persisted);
    if persisted && encoded.len() > crate::persisted::INTERNAL_FRAME_BYTES {
        state.borrow_mut().remove_operation(&id);
        return Some(ws::Message::Text(
            json!({"id": id, "type": "error", "payload": [{
                "message": "Persisted operation exceeds the internal WebSocket budget",
                "extensions": {"code": "REQUEST_TOO_LARGE"}
            }]})
            .to_string()
            .into(),
        ));
    }
    let (internal, connection_continuity, mut internal_closed) = {
        let state = state.borrow();
        (
            state.internal_sink.clone(),
            state.connection_continuity.clone(),
            state.internal_closed.clone(),
        )
    };
    struct PendingSubscribeGuard {
        state: SharedConnectionState,
        connection_continuity: Option<Arc<InternalConnectionContinuity>>,
    }
    impl Drop for PendingSubscribeGuard {
        fn drop(&mut self) {
            if let Some(slot) = &self.connection_continuity {
                slot.clear();
            }
            self.state.borrow_mut().pending_early_reply = None;
        }
    }
    if let Some(internal) = internal {
        let pending_guard = PendingSubscribeGuard {
            state: state.clone(),
            connection_continuity: connection_continuity.clone(),
        };
        let bound_rx = connection_continuity
            .as_ref()
            .map(|slot| slot.install(continuity_id));
        let (early_tx, early_rx) = hive_router::tokio::sync::oneshot::channel();
        state.borrow_mut().pending_early_reply = Some((internal_id.clone(), early_tx));
        if internal
            .send(ws::Message::Text(encoded.into()))
            .await
            .is_ok()
        {
            if let Some(bound_rx) = bound_rx {
                let handoff_timeout = state.borrow().gateway.config.connection_init_timeout;
                let wait_closed = async {
                    if let Some(closed) = internal_closed.as_mut() {
                        let _ = closed.wait_for(|closed| *closed).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };
                let timed_out = hive_router::tokio::select! {
                    life = bound_rx => {
                        let mut state = state.borrow_mut();
                        if let Some(operation) = state.operation_by_internal_id_mut(&internal_id) {
                            operation.life = life.ok().flatten();
                        }
                        false
                    }
                    _ = early_rx => false,
                    _ = wait_closed => false,
                    _ = hive_router::tokio::time::sleep(handoff_timeout) => true,
                };
                // Clear the pending binding slot immediately so a late Hive
                // hook cannot consume a timed-out operation's slot.
                drop(pending_guard);
                if timed_out {
                    let removed = {
                        let mut state = state.borrow_mut();
                        if state
                            .operations
                            .get(&id)
                            .is_some_and(|operation| operation.internal_id == internal_id)
                        {
                            state.remove_operation(&id);
                            true
                        } else {
                            false
                        }
                    };
                    let complete = json!({"id": internal_id, "type": "complete"});
                    let metrics = state.borrow().gateway.metrics.clone();
                    send_best_effort(
                        &internal,
                        ws::Message::Text(complete.to_string().into()),
                        &metrics,
                    )
                    .await;
                    if removed {
                        return Some(ws::Message::Text(continuity_error(&id).to_string().into()));
                    }
                }
            }
            return None;
        }
        if private_connection_ended(&state).await {
            return None;
        }
    }
    let mut state = state.borrow_mut();
    if state
        .operations
        .get(&id)
        .is_some_and(|operation| operation.internal_id == internal_id)
    {
        state.remove_operation(&id);
    }
    state.terminate_with_public_close(1011, "Subscription transport unavailable")
}

/// Every operation-scoped `error` frame that `forward_subscribe` answers
/// itself is sent before the operation reaches Hive, so nothing ran. Close
/// frames and forwarded operations are unchanged.
fn mark_subscribe_refusal(reply: ws::Message, refusal_outcome: bool) -> ws::Message {
    let ws::Message::Text(text) = &reply else {
        return reply;
    };
    if !refusal_outcome {
        return reply;
    }
    let Ok(mut message) = serde_json::from_str::<Value>(text) else {
        return reply;
    };
    if message.get("type").and_then(Value::as_str) != Some("error") {
        return reply;
    }
    crate::outcome::mark_refused_frame(&mut message);
    ws::Message::Text(message.to_string().into())
}

fn encode_operation_variables(
    message: &mut Value,
    internal_max_bytes: usize,
    exact_budget: bool,
) -> String {
    let Some(payload) = message.get_mut("payload").and_then(Value::as_object_mut) else {
        return message.to_string();
    };
    let mut candidates = payload
        .get("variables")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|variables| variables.iter())
        .filter(|(_, value)| {
            value.is_null() || value.is_boolean() || value.is_number() || value.is_string()
        })
        .filter_map(|(name, value)| {
            let encoded = value.to_string();
            let bytes = if exact_budget {
                serde_json::to_string(name)
                    .expect("JSON variable name")
                    .len()
                    + encoded.len()
                    + 2
            } else {
                name.len() + encoded.len()
            };
            (encoded.len() <= MAX_AUTHORIZATION_VARIABLE_VALUE_BYTES)
                .then(|| (name.to_owned(), value.clone(), bytes))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| left.0.cmp(&right.0));

    let mut projected = serde_json::Map::new();
    let mut projected_bytes = if exact_budget { 2_usize } else { 0_usize };
    for (name, value, encoded_bytes) in candidates {
        if projected_bytes.saturating_add(encoded_bytes) > MAX_AUTHORIZATION_VARIABLE_BYTES {
            break;
        }
        projected_bytes += encoded_bytes;
        projected.insert(name, value);
    }

    let extensions = payload.entry("extensions").or_insert_with(|| json!({}));
    let Some(extensions) = extensions.as_object_mut() else {
        return message.to_string();
    };
    // The public gateway is the only writer trusted by the private Hive
    // endpoint. Replace client-supplied reserved metadata with a small scalar
    // projection. Large data variables remain only in the standard variables
    // object, while missing authorization values fail closed at analysis.
    extensions.insert(
        INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION.to_owned(),
        Value::Object(projected),
    );

    let encoded = message.to_string();
    // Persisted forwarding refuses oversized operations as a whole and keeps
    // the entire authorization projection.
    if exact_budget || encoded.len() <= internal_max_bytes {
        return encoded;
    }

    // These lookups cannot fail: the `extensions` object was checked and the
    // projection object inserted a few lines above, and nothing replaced them.
    let extensions = message["payload"]["extensions"]
        .as_object_mut()
        .expect("extensions object installed above");
    let projected = extensions
        .get_mut(INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION)
        .and_then(Value::as_object_mut)
        .expect("projection object installed above");

    // Compact JSON charges the encoded key, colon and encoded value for each
    // entry, plus a comma when another entry remains. Use those exact sizes
    // to choose the trim point before re-encoding the message.
    let mut encoded_len = encoded.len();
    while encoded_len > internal_max_bytes {
        let Some(name) = projected.keys().next_back().cloned() else {
            extensions.remove(INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION);
            break;
        };
        // The key was just read from this map, so the removal cannot miss.
        let value = projected.remove(&name).expect("key selected above");
        let entry = serde_json::to_string(&name)
            .expect("JSON variable name")
            .len()
            + 1
            + value.to_string().len();
        // Plain subtraction cannot underflow: `encoded_len` starts as the size
        // of the whole message, which contains every entry removed here and
        // each entry's separating comma, so the running total never drops
        // below the size of what is left. Saturating arithmetic would only
        // hide a broken size computation, and the loop ends as soon as the
        // map is empty.
        encoded_len -= entry + usize::from(!projected.is_empty());
    }
    message.to_string()
}

async fn forward_complete(mut message: Value, state: SharedConnectionState) -> Option<ws::Message> {
    if state.borrow().phase != ConnectionPhase::Ready {
        return state
            .borrow_mut()
            .terminate_with_public_close(4401, "Connection is not acknowledged");
    }
    let Some(id) = message.get("id").and_then(Value::as_str).map(str::to_owned) else {
        return state
            .borrow_mut()
            .terminate_with_public_close(4400, "Subscription ID is required");
    };
    let internal_id = {
        let mut state = state.borrow_mut();
        if state.pending_subscribes.remove(&id).is_some() {
            return None;
        }
        let internal_id = state
            .operations
            .get(&id)
            .map(|operation| operation.internal_id.clone());
        state.remove_operation(&id);
        internal_id
    }?;
    // Honor the same FIFO gate before forwarding `complete` to Hive so a
    // `complete` for an in-flight `subscribe` reaches Hive after that
    // `subscribe` finishes its continuity handoff.
    let subscribe_gate = state.borrow().subscribe_gate.clone();
    let _subscribe_guard = subscribe_gate.lock().await;
    if state.borrow().phase != ConnectionPhase::Ready {
        return None;
    }
    message["id"] = Value::String(internal_id);
    let internal = state.borrow().internal_sink.clone();
    if let Some(internal) = internal
        && internal
            .send(ws::Message::Text(message.to_string().into()))
            .await
            .is_ok()
    {
        return None;
    }
    // An operation ends with the private connection that ran it.
    if private_connection_ended(&state).await {
        return None;
    }
    state
        .borrow_mut()
        .terminate_with_public_close(1011, "Subscription transport unavailable")
}

fn operation_limit_error(id: &str) -> ws::Message {
    ws::Message::Text(
        json!({
            "type": "error",
            "id": id,
            "payload": [{
                "message": "WebSocket operation limit exceeded",
                "extensions": {"code": "SUBSCRIPTION_LIMIT_EXCEEDED"}
            }]
        })
        .to_string()
        .into(),
    )
}

fn close_message(code: u16, description: &str) -> ws::Message {
    ws::Message::Close(Some(ws::CloseReason {
        code: code.into(),
        description: Some(description.to_owned()),
    }))
}

/// Sends a best-effort close or completion to a peer that may already have
/// gone. A failure only means the peer closed first, so it is counted rather
/// than propagated. Neither the message nor the peer is recorded.
async fn send_best_effort(sink: &impl ControlSink, message: ws::Message, metrics: &RouterMetrics) {
    if !sink.send_control(message).await {
        metrics.websocket_send_failed();
    }
}

/// A WebSocket peer that accepts one best-effort control message.
trait ControlSink {
    /// Attempts the send; `false` means the peer was already gone.
    fn send_control(&self, message: ws::Message) -> impl std::future::Future<Output = bool>;
}

impl ControlSink for ws::WsSink {
    fn send_control(&self, message: ws::Message) -> impl std::future::Future<Output = bool> {
        let sent = self.send(message);
        async move { sent.await.is_ok() }
    }
}

impl ControlSink for PublicWsSink {
    fn send_control(&self, message: ws::Message) -> impl std::future::Future<Output = bool> {
        let sink = self.clone();
        async move { sink.send(message).await.is_ok() }
    }
}

/// The operation-scoped refusal when a connection's expanded scopes can no
/// longer be confirmed, matching the HTTP refusal.
fn authority_unavailable_error(id: &str) -> Value {
    json!({"id": id, "type": "error", "payload": [{
        "message": "authentication service unavailable",
        "extensions": {"code": "UNAUTHENTICATED"}
    }]})
}

/// The terminal error for a subscription ended because the connection's
/// effective scopes changed; the client may resubscribe under the new scopes.
fn authorization_changed_error(id: &str) -> Value {
    json!({"id": id, "type": "error", "payload": [{
        "message": "Authorization changed; resubscribe",
        "extensions": {"code": "SUBSCRIPTION_AUTHORIZATION_CHANGED"}
    }]})
}

/// Re-checks the connection's authority and verification key set. When a
/// credential is revoked (`InvalidCredential`), closes the socket with `4401`.
/// When expanded scopes lapse or change, ends the connection's subscriptions
/// with the matching terminal error. Subscriptions keep running when unchanged.
async fn enforce_authority(state: &SharedConnectionState) -> AuthorityCheck {
    enum Action {
        None,
        CloseInvalid {
            termination: ConnectionTermination,
            public: Option<PublicWsSink>,
            metrics: Arc<RouterMetrics>,
        },
        EndSubscriptions {
            check: AuthorityCheck,
            ended: Vec<(String, String)>,
            public: Option<PublicWsSink>,
            internal: Option<ws::WsSink>,
            metrics: Arc<RouterMetrics>,
        },
    }

    let action = {
        let mut state = state.borrow_mut();
        if state.phase == ConnectionPhase::Closed {
            return AuthorityCheck::Unchanged;
        }
        let check = state.confirm_authority();
        match check {
            AuthorityCheck::Unchanged => Action::None,
            AuthorityCheck::InvalidCredential => {
                let public = state.public_sink.clone();
                let metrics = state.gateway.metrics.clone();
                let termination = state.terminate();
                Action::CloseInvalid {
                    termination,
                    public,
                    metrics,
                }
            }
            AuthorityCheck::ScopesChanged | AuthorityCheck::Unavailable => {
                Action::EndSubscriptions {
                    check,
                    ended: state.end_subscriptions_for_lapsed_authority(),
                    public: state.public_sink.clone(),
                    internal: state.internal_sink.clone(),
                    metrics: state.gateway.metrics.clone(),
                }
            }
        }
    };
    match action {
        Action::None => AuthorityCheck::Unchanged,
        Action::CloseInvalid {
            termination,
            public,
            metrics,
        } => {
            if let Some(internal) = termination.internal_sink {
                send_best_effort(
                    &internal,
                    close_message(1000, "Bearer credential revoked"),
                    &metrics,
                )
                .await;
            }
            if termination.first
                && let Some(public) = &public
            {
                send_best_effort(
                    public,
                    close_message(4401, "Invalid bearer credential"),
                    &metrics,
                )
                .await;
            }
            AuthorityCheck::InvalidCredential
        }
        Action::EndSubscriptions {
            check,
            ended,
            public,
            internal,
            metrics,
        } => {
            let error = if check == AuthorityCheck::ScopesChanged {
                authorization_changed_error
            } else {
                authority_unavailable_error
            };
            for (id, internal_id) in ended {
                if let Some(public) = &public {
                    send_best_effort(
                        public,
                        ws::Message::Text(error(&id).to_string().into()),
                        &metrics,
                    )
                    .await;
                }
                if let Some(internal) = &internal {
                    let complete = json!({"id": internal_id, "type": "complete"});
                    send_best_effort(
                        internal,
                        ws::Message::Text(complete.to_string().into()),
                        &metrics,
                    )
                    .await;
                }
            }
            check
        }
    }
}

/// Resets [`SubscriptionGateway::authority_watch_state`] if the shared
/// authority monitor task is cancelled, dropped before its first poll, or
/// panics before reaching its normal idle shutdown.
struct AuthorityWatchGuard {
    gateway: std::sync::Weak<SubscriptionGateway>,
    generation: u64,
    active: bool,
}

impl AuthorityWatchGuard {
    fn new(gateway: std::sync::Weak<SubscriptionGateway>, generation: u64) -> Self {
        Self {
            gateway,
            generation,
            active: true,
        }
    }
}

impl Drop for AuthorityWatchGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Some(gateway) = self.gateway.upgrade() {
            let mut state = gateway
                .authority_watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.active_generation == Some(self.generation) {
                state.active_generation = None;
            }
        }
    }
}

/// Single gateway-wide authority monitor shared by every open WebSocket.
///
/// Wakes immediately when the provider supports in-process change notifications
/// (such as [`crate::JwksAuthenticationProvider`]), and also checks once per
/// [`AUTHORITY_GENERATION_POLL`] so TTL-based key-set staleness or custom
/// providers without push hooks notify all connections through one shared
/// `watch` channel instead of spawning a 500 ms timer per socket. Exits cleanly
/// when no WebSocket receivers remain, and restarts lazily on the next socket.
///
/// A panic in the provider makes every connection check its own authority, and
/// the monitor goes on.
async fn run_shared_authority_monitor(
    gateway: std::sync::Weak<SubscriptionGateway>,
    mut last: (Option<u64>, Option<u64>),
    mut guard: AuthorityWatchGuard,
) {
    loop {
        let monitor = monitor_shared_authority(&gateway, &mut last, &mut guard);
        if contain("shared authority monitor", monitor).await.is_some() {
            return;
        }
        if let Some(gateway) = gateway.upgrade() {
            gateway
                .authority_watch_tx
                .send_modify(|seq| *seq = seq.wrapping_add(1));
        }
        hive_router::tokio::time::sleep(AUTHORITY_GENERATION_POLL).await;
    }
}

async fn monitor_shared_authority(
    gateway: &std::sync::Weak<SubscriptionGateway>,
    last: &mut (Option<u64>, Option<u64>),
    guard: &mut AuthorityWatchGuard,
) {
    loop {
        let Some(gateway) = gateway.upgrade() else {
            return;
        };
        // Subscribe to provider notifications before reading generations so a
        // change committed during the read is never lost.
        let notify = gateway.authentication.wait_for_authority_change();
        let current = (
            gateway.authentication.authority_generation(),
            gateway.authentication.verification_generation(),
        );
        if current != *last {
            *last = current;
            gateway
                .authority_watch_tx
                .send_modify(|seq| *seq = seq.wrapping_add(1));
            continue;
        }
        let mut all_closed = false;
        {
            let closed = gateway.authority_watch_tx.closed();
            match notify {
                Some(notify) => {
                    hive_router::tokio::select! {
                        _ = notify => {}
                        _ = hive_router::tokio::time::sleep(AUTHORITY_GENERATION_POLL) => {}
                        _ = closed => { all_closed = true; }
                    }
                }
                None => {
                    hive_router::tokio::select! {
                        _ = hive_router::tokio::time::sleep(AUTHORITY_GENERATION_POLL) => {}
                        _ = closed => { all_closed = true; }
                    }
                }
            }
        }
        if all_closed {
            let mut state = gateway
                .authority_watch_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if gateway.authority_watch_tx.receiver_count() > 0 {
                continue;
            }
            // Disarm the drop guard and clear the active generation under the
            // same mutex that serializes `subscribe_authority_watch_with_handle`
            // so a concurrent subscriber can never observe the monitor as
            // running right before shutdown clears it.
            guard.active = false;
            if state.active_generation == Some(guard.generation) {
                state.active_generation = None;
            }
            return;
        }
    }
}

/// Watches an authenticated connection without client activity: at its own
/// expanded-scope deadline (when present) and whenever the gateway's shared
/// authority watch channel signals a changed authority or verification key
/// generation, including a key set that stops reporting one because it went
/// stale. A revoked credential, or one the tracked key set can no longer
/// verify, closes the socket with `4401`; a lapse of expanded-scope authority
/// ends its subscriptions with [`authority_unavailable_error`] (the connection
/// stays open and recovers with the authority); changed effective scopes end
/// them with [`authorization_changed_error`].
fn spawn_authority_watch(
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    mut authority_watch: hive_router::tokio::sync::watch::Receiver<u64>,
) {
    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        loop {
            let deadline_delay = {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let state = state.borrow();
                if state.phase == ConnectionPhase::Closed {
                    return;
                }
                let Some(authority) = &state.authority else {
                    return;
                };
                authority.valid_until.map(|valid_until| {
                    valid_until
                        .saturating_duration_since(state.gateway.authentication.monotonic_now())
                        .max(std::time::Duration::from_millis(10))
                })
            };
            match deadline_delay {
                Some(delay) => {
                    hive_router::tokio::select! {
                        changed = authority_watch.changed() => {
                            if changed.is_err() {
                                return;
                            }
                        }
                        _ = hive_router::tokio::time::sleep(delay) => {}
                        _ = sink.on_disconnect() => return,
                    }
                }
                None => {
                    hive_router::tokio::select! {
                        changed = authority_watch.changed() => {
                            if changed.is_err() {
                                return;
                            }
                        }
                        _ = sink.on_disconnect() => return,
                    }
                }
            }
            let Some(shared) = state.upgrade() else {
                return;
            };
            match enforce_authority(&shared).await {
                AuthorityCheck::InvalidCredential => return,
                AuthorityCheck::Unavailable => {
                    drop(shared);
                    hive_router::tokio::select! {
                        changed = authority_watch.changed() => {
                            if changed.is_err() {
                                return;
                            }
                        }
                        _ = hive_router::tokio::time::sleep(AUTHORITY_RETRY) => {}
                        _ = sink.on_disconnect() => return,
                    }
                }
                AuthorityCheck::Unchanged | AuthorityCheck::ScopesChanged => {}
            }
        }
    };
    spawn_connection_task("WebSocket authority watch", watched, watched_sink, task);
}

/// Sends periodic WebSocket `Ping` frames on quiet connections and closes
/// sockets that stay unresponsive past `idle_timeout` with code `4408`.
fn spawn_idle_watchdog(
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    idle_timeout: Duration,
    ping_interval: Duration,
) {
    enum IdleAction {
        Continue,
        Ping(Arc<RouterMetrics>),
        Close(ConnectionTermination, Arc<RouterMetrics>),
    }

    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        let mut ping_sent_at: Option<Instant> = None;
        loop {
            let sleep_for = {
                let Some(state) = state.upgrade() else {
                    return;
                };
                let state = state.borrow();
                if state.phase == ConnectionPhase::Closed {
                    return;
                }
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(state.last_activity);
                if elapsed >= idle_timeout {
                    Duration::ZERO
                } else {
                    let until_idle = idle_timeout.saturating_sub(elapsed);
                    let until_ping = match ping_sent_at {
                        Some(sent) if sent >= state.last_activity => until_idle,
                        _ => ping_interval.saturating_sub(elapsed),
                    };
                    until_idle.min(until_ping)
                }
            };
            if !sleep_for.is_zero() {
                hive_router::tokio::select! {
                    _ = hive_router::tokio::time::sleep(sleep_for) => {}
                    _ = sink.on_disconnect() => return,
                }
            }
            let Some(shared) = state.upgrade() else {
                return;
            };
            let action = {
                let mut state = shared.borrow_mut();
                if state.phase == ConnectionPhase::Closed {
                    return;
                }
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(state.last_activity);
                if elapsed >= idle_timeout {
                    IdleAction::Close(state.terminate(), state.gateway.metrics.clone())
                } else if elapsed >= ping_interval
                    && !ping_sent_at.is_some_and(|sent| sent >= state.last_activity)
                {
                    ping_sent_at = Some(now);
                    IdleAction::Ping(state.gateway.metrics.clone())
                } else {
                    IdleAction::Continue
                }
            };
            match action {
                IdleAction::Continue => {}
                IdleAction::Ping(metrics) => {
                    if !sink
                        .send_control(ws::Message::Ping(Default::default()))
                        .await
                    {
                        metrics.websocket_send_failed();
                        shared.borrow_mut().terminate_and_close_internal();
                        return;
                    }
                }
                IdleAction::Close(termination, metrics) => {
                    if let Some(internal) = termination.internal_sink {
                        send_best_effort(
                            &internal,
                            close_message(1000, "Connection idle timeout"),
                            &metrics,
                        )
                        .await;
                    }
                    if termination.first {
                        send_best_effort(
                            &sink,
                            close_message(4408, "Connection idle timeout"),
                            &metrics,
                        )
                        .await;
                    }
                    return;
                }
            }
        }
    };
    spawn_connection_task("WebSocket idle watchdog", watched, watched_sink, task);
}

fn continuity_error(id: &str) -> Value {
    json!({"id": id, "type": "error", "payload": [{
        "message": "Subscription continuity lost; resubscribe and refetch",
        "extensions": {"code": "SUBSCRIPTION_CONTINUITY_LOST"}
    }]})
}

fn spawn_continuity_watch(
    state: Weak<RefCell<ConnectionState>>,
    sink: PublicWsSink,
    mut receiver: hive_router::tokio::sync::watch::Receiver<u64>,
) {
    let Some(initial) = state.upgrade() else {
        return;
    };
    let mut local = initial.borrow().local_loss.subscribe();
    drop(initial);
    let (watched, watched_sink) = (state.clone(), sink.clone());
    let task = async move {
        loop {
            hive_router::tokio::select! {
                result = local.changed() => if result.is_err() { break; },
                result = receiver.changed() => if result.is_err() { break; },
                _ = sink.on_disconnect() => break,
            }
            let Some(state) = state.upgrade() else {
                break;
            };
            receiver.borrow_and_update();
            local.borrow_and_update();
            let (ids, internal) = {
                let mut state = state.borrow_mut();
                if state.phase == ConnectionPhase::Closed {
                    break;
                }
                let ids = state
                    .operations
                    .iter()
                    .filter(|(_, operation)| state.operation_lost(operation))
                    .map(|(id, operation)| (id.clone(), operation.internal_id.clone()))
                    .collect::<Vec<_>>();
                for (id, _) in &ids {
                    state.remove_operation(id);
                }
                (ids, state.internal_sink.clone())
            };
            if !notify_lost_subscriptions(ids, internal.as_ref(), &sink, &state).await {
                return;
            }
        }
    };
    spawn_connection_task("WebSocket continuity watch", watched, watched_sink, task);
}

async fn notify_lost_subscriptions(
    ids: Vec<(String, String)>,
    internal: Option<&impl ControlSink>,
    sink: &PublicWsSink,
    state: &SharedConnectionState,
) -> bool {
    for (id, internal_id) in ids {
        if state.borrow().phase == ConnectionPhase::Closed {
            return false;
        }
        if !send_bounded_control_or_terminate(sink, state, continuity_error(&id).to_string()).await
        {
            return false;
        }
        if let Some(internal) = internal {
            let complete = json!({"id": internal_id, "type": "complete"});
            let metrics = state.borrow().gateway.metrics.clone();
            send_best_effort(
                internal,
                ws::Message::Text(complete.to_string().into()),
                &metrics,
            )
            .await;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::ntex::{self, web};

    /// The pre-parse test entry point: frames arrive as text.
    fn public_server_message(bytes: &[u8], state: &SharedConnectionState) -> Option<String> {
        // Malformed fixture payloads have no translatable message.
        super::public_server_message(serde_json::from_slice(bytes).ok()?, state)
    }

    #[derive(Debug)]
    struct UnusedAuthentication;

    impl AuthenticationProvider for UnusedAuthentication {
        fn authenticate_bearer(
            &self,
            _: &str,
        ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
            unreachable!("frame translation does not authenticate")
        }
    }

    fn operation_test_state(gateway: Arc<SubscriptionGateway>) -> SharedConnectionState {
        let mut operations = BTreeMap::new();
        let mut internal_to_public = HashMap::new();
        for (id, query) in [
            ("sub", "subscription { changed }"),
            ("sibling", "subscription { other }"),
            ("query", "query { value }"),
            ("mutation", "mutation { update }"),
        ] {
            gateway.add_operation();
            internal_to_public.insert(id.into(), id.into());
            operations.insert(
                id.into(),
                Operation {
                    internal_id: id.into(),
                    epoch: gateway.internal.continuity.epoch(),
                    subscription: selected_subscription(
                        &json!({"payload": {"query": query}}),
                        DocumentLimits::default(),
                        None,
                    )
                    .unwrap(),
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        Rc::new(RefCell::new(ConnectionState {
            gateway,
            phase: ConnectionPhase::Ready,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations,
            internal_to_public,
            next_operation: 0,
            permit: None,
            authority: None,
            public_sink: None,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }))
    }

    fn test_gateway() -> Arc<SubscriptionGateway> {
        SubscriptionGateway::new(
            SubscriptionConfig::default(),
            Arc::new(UnusedAuthentication),
            InternalSubscriptionEndpoint::generate().unwrap(),
            "127.0.0.1:12345".parse().unwrap(),
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        )
    }

    /// Panics at its first generation check and then reports an unchanged one.
    #[derive(Debug, Default)]
    struct PanickingOnceAuthentication {
        checks: std::sync::atomic::AtomicUsize,
    }

    impl AuthenticationProvider for PanickingOnceAuthentication {
        fn authenticate_bearer(
            &self,
            _: &str,
        ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
            unreachable!("the generation does not change")
        }

        fn authority_generation(&self) -> Option<u64> {
            let check = self.checks.fetch_add(1, Ordering::AcqRel);
            assert_ne!(check, 0, "synthetic failure");
            Some(1)
        }
    }

    fn panicking_once_gateway() -> Arc<SubscriptionGateway> {
        let mut gateway = test_gateway();
        Arc::get_mut(&mut gateway).unwrap().authentication =
            Arc::new(PanickingOnceAuthentication::default());
        gateway
    }

    #[ntex::test]
    async fn a_panic_while_forwarding_a_subscribe_ends_that_operation_only() {
        let state = operation_test_state(panicking_once_gateway());
        state.borrow_mut().authority = Some(ConnectionAuthority {
            bearer: "bearer-token".to_owned(),
            valid_until: None,
            authority_generation: Some(1),
            verification_generation: None,
            scopes: Vec::new(),
        });
        let before = state.borrow().operations.len();
        let subscribe = |query: &str| {
            let message = json!({"id": "new", "type": "subscribe", "payload": {"query": query}});
            forward_subscribe_contained(message, state.clone())
        };
        let Some(ws::Message::Text(reply)) = subscribe("query { value }").await else {
            panic!("the client gets an answer");
        };
        assert_eq!(
            serde_json::from_slice::<Value>(reply.as_bytes()).unwrap(),
            json!({"id": "new", "type": "error", "payload": [{
                "message": "Internal server error",
                "extensions": {"code": "INTERNAL_SERVER_ERROR"}
            }]})
        );
        {
            let state = state.borrow();
            assert_eq!(state.phase, ConnectionPhase::Ready);
            assert_eq!(state.operations.len(), before);
            assert!(state.pending_subscribes.is_empty());
            assert!(state.subscribe_gate.try_lock().is_ok());
        }
        // The same ID reaches document validation now.
        let Some(ws::Message::Text(reply)) = subscribe("query {").await else {
            panic!("the client gets an answer");
        };
        let reply = serde_json::from_slice::<Value>(reply.as_bytes()).unwrap();
        assert_ne!(
            reply["payload"][0]["extensions"]["code"],
            "INTERNAL_SERVER_ERROR"
        );
    }

    #[ntex::test]
    async fn a_panic_while_handling_another_message_closes_the_connection() {
        let gateway = test_gateway();
        let (io, _peer) = hive_router::ntex::io::testing::IoTest::create();
        let io = hive_router::ntex::io::Io::new(io, SharedCfg::default());
        let sink = PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new());
        let permit = gateway.try_reserve_pending_connection().unwrap();
        let service = create_connection_service(sink, gateway.clone(), permit, true).await;
        let service = Pipeline::new((), service);
        // `UnusedAuthentication` panics when it is asked to verify a bearer.
        let init = json!({
            "type": "connection_init",
            "payload": {"Authorization": "Bearer bearer-token"}
        });
        let init = ws::Frame::Text(init.to_string().into());
        let reply = service.call(DispatchItem::Item(init)).await.unwrap();
        let Some(ws::Message::Close(Some(reason))) = reply else {
            panic!("expected a close message, got {reply:?}");
        };
        assert_eq!(u16::from(reason.code), 1011);
        assert_eq!(reason.description.as_deref(), Some("Internal server error"));
        // Later messages are ignored, and the connection's slot is free again.
        let ping = DispatchItem::Item(ws::Frame::Ping("again".into()));
        assert!(service.call(ping).await.unwrap().is_none());
        assert_eq!(gateway.pending_connections.load(Ordering::Acquire), 0);
    }

    #[ntex::test]
    async fn the_shared_authority_monitor_survives_a_panic() {
        let gateway = panicking_once_gateway();
        let mut notified = gateway.authority_watch_tx.subscribe();
        let monitor = run_shared_authority_monitor(
            Arc::downgrade(&gateway),
            (None, None),
            AuthorityWatchGuard::new(Arc::downgrade(&gateway), 0),
        );
        rt::spawn(monitor);
        // First for the failure, so that no connection relies on a stale
        // authority, and then for the generation the provider reports.
        for _ in 0..2 {
            let notified = notified.changed();
            let notified = hive_router::tokio::time::timeout(Duration::from_secs(5), notified);
            notified.await.unwrap().unwrap();
        }
    }

    #[test]
    fn a_hook_refusal_in_a_raw_next_frame_becomes_an_error_frame() {
        use crate::document_limits::DocumentRefusal;

        for refusal in DocumentRefusal::ALL {
            let errors = json!([{
                "message": refusal.message(),
                "extensions": {"code": refusal.code()}
            }]);
            let payload = json!({"errors": errors}).to_string();
            assert!(payload.len() <= DOCUMENT_REFUSAL_PAYLOAD_MAX_BYTES);
            for id in ["query", "sub"] {
                let state = operation_test_state(test_gateway());
                let text = public_next_message(id, payload.as_bytes(), &state).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap(),
                    json!({"id": id, "type": "error", "payload": errors}),
                    "{refusal:?}"
                );
                // The operation ended, so Hive's trailing complete is dropped.
                assert!(state.borrow().public_id_for_internal(id).is_none());
                assert!(
                    super::public_server_message(json!({"id": id, "type": "complete"}), &state)
                        .is_none()
                );
            }
        }

        // Results, and errors the hook does not raise, keep the raw path and
        // the operation.
        let message = DocumentRefusal::Fields.message();
        for payload in [
            json!({"data": {"value": 1}}),
            json!({"data": null, "errors": [
                {"message": message, "extensions": {"code": "OTHER"}}
            ]}),
            json!({"data": null, "errors": [{"message": message, "extensions": {
                "code": "OPERATION_LIMIT_EXCEEDED", "service": "products"
            }}]}),
        ] {
            let state = operation_test_state(test_gateway());
            let raw = payload.to_string();
            let text = public_next_message("query", raw.as_bytes(), &state).unwrap();
            assert_eq!(
                text,
                format!(r#"{{"id":"query","type":"next","payload":{raw}}}"#)
            );
            assert!(state.borrow().public_id_for_internal("query").is_some());
        }
    }

    #[ntex::test]
    async fn a_private_connection_that_ran_nothing_is_not_replaced() {
        // Nothing listens there: an attempt shows in the recovery state only.
        let state = operation_test_state(test_gateway());
        state.borrow_mut().recovery.bearer = Some("bearer-token".to_owned());
        let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
        let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
        let sink = PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new());
        for (sent, replaced) in [(0, false), (1, true), (1, false), (2, true)] {
            state.borrow_mut().next_operation = sent;
            assert!(!replace_private_connection(&sink, &state).await);
            let attempted = state.borrow_mut().recovery.acknowledged.take().is_some();
            assert_eq!(attempted, replaced, "{sent}");
        }
    }

    #[ntex::test]
    async fn private_connection_replacement_limit_recovers_one_per_quiet_period() {
        hive_router::tokio::time::pause();

        let gateway_with_idle = |idle_timeout: Duration| {
            SubscriptionGateway::new(
                SubscriptionConfig::default().with_idle_timeout(idle_timeout),
                Arc::new(UnusedAuthentication),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:12345".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            )
        };

        // Default idle_timeout (60 s): one replacement is restored for each
        // full 60 s quiet period, not the full burst of three.
        {
            let gateway = test_gateway();
            let period = gateway.config.idle_timeout;
            let state = operation_test_state(gateway);
            state.borrow_mut().recovery.bearer = Some("bearer-token".to_owned());
            let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
            let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
            let sink = PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new());

            let attempt = |operation: u64| {
                let sink = sink.clone();
                let state = state.clone();
                async move {
                    state.borrow_mut().next_operation = operation;
                    assert!(!replace_private_connection(&sink, &state).await);
                    state.borrow_mut().recovery.acknowledged.take().is_some()
                }
            };

            // Failures spaced closer than the period still exhaust the limit
            // even when the span from the first failure exceeds the period.
            assert!(attempt(1).await);
            hive_router::tokio::time::advance(period / 2).await;
            assert!(attempt(2).await);
            hive_router::tokio::time::advance(period / 2).await;
            assert!(attempt(3).await);
            hive_router::tokio::time::advance(period - Duration::from_secs(1)).await;
            assert!(
                !attempt(4).await,
                "a connection that keeps failing before a full quiet period must still close"
            );

            // Completing one quiet period restores exactly one replacement.
            hive_router::tokio::time::advance(Duration::from_secs(1)).await;
            assert!(
                attempt(5).await,
                "one quiet period must restore one replacement"
            );
            assert!(
                !attempt(6).await,
                "a single quiet period must not restore more than one replacement"
            );

            // Two quiet periods restore two replacements.
            hive_router::tokio::time::advance(period * 2).await;
            assert!(attempt(7).await);
            assert!(attempt(8).await);
            assert!(
                !attempt(9).await,
                "two quiet periods must restore exactly two replacements"
            );
        }

        // A short idle_timeout is clamped to the 60-second lower limit.
        {
            let state = operation_test_state(gateway_with_idle(Duration::from_secs(5)));
            state.borrow_mut().recovery.bearer = Some("bearer-token".to_owned());
            let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
            let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
            let sink = PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new());
            for op in 1..=3 {
                state.borrow_mut().next_operation = op;
                assert!(!replace_private_connection(&sink, &state).await);
                assert!(state.borrow_mut().recovery.acknowledged.take().is_some());
            }
            hive_router::tokio::time::advance(Duration::from_secs(10)).await;
            state.borrow_mut().next_operation = 4;
            assert!(!replace_private_connection(&sink, &state).await);
            assert!(
                state.borrow_mut().recovery.acknowledged.take().is_none(),
                "a short idle_timeout must not shorten the recovery period below 60 seconds"
            );
            hive_router::tokio::time::advance(Duration::from_secs(50)).await;
            state.borrow_mut().next_operation = 5;
            assert!(!replace_private_connection(&sink, &state).await);
            assert!(
                state.borrow_mut().recovery.acknowledged.take().is_some(),
                "60 quiet seconds must restore one replacement"
            );
            state.borrow_mut().next_operation = 6;
            assert!(!replace_private_connection(&sink, &state).await);
            assert!(state.borrow_mut().recovery.acknowledged.take().is_none());
        }

        // A longer idle_timeout requires the full configured idle_timeout.
        {
            let state = operation_test_state(gateway_with_idle(Duration::from_secs(120)));
            state.borrow_mut().recovery.bearer = Some("bearer-token".to_owned());
            let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
            let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
            let sink = PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new());
            for op in 1..=3 {
                state.borrow_mut().next_operation = op;
                assert!(!replace_private_connection(&sink, &state).await);
                assert!(state.borrow_mut().recovery.acknowledged.take().is_some());
            }
            hive_router::tokio::time::advance(Duration::from_secs(60)).await;
            state.borrow_mut().next_operation = 4;
            assert!(!replace_private_connection(&sink, &state).await);
            assert!(
                state.borrow_mut().recovery.acknowledged.take().is_none(),
                "a longer idle_timeout must still wait the full idle_timeout"
            );
            hive_router::tokio::time::advance(Duration::from_secs(60)).await;
            state.borrow_mut().next_operation = 5;
            assert!(!replace_private_connection(&sink, &state).await);
            assert!(
                state.borrow_mut().recovery.acknowledged.take().is_some(),
                "120 quiet seconds must restore one replacement"
            );
        }
    }

    #[ntex::test]
    async fn spawn_connection_task_closes_connection_with_1011_after_panic() {
        let gateway = test_gateway();
        let state = operation_test_state(gateway.clone());
        let (client, server) = hive_router::ntex::io::testing::IoTest::create();
        client.remote_buffer_cap(64 * 1024);
        let client_io = hive_router::ntex::io::Io::new(client, SharedCfg::default());
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        // A task that finishes without panicking leaves the connection ready.
        let (done_tx, done_rx) = hive_router::tokio::sync::oneshot::channel();
        spawn_connection_task(
            "test healthy connection task",
            Rc::downgrade(&state),
            sink.clone(),
            async move {
                let _ = done_tx.send(());
            },
        );
        hive_router::tokio::time::timeout(Duration::from_secs(5), done_rx)
            .await
            .expect("healthy connection task should complete")
            .expect("completion channel should receive");
        assert_eq!(state.borrow().phase, ConnectionPhase::Ready);

        // A task that panics is contained and closes the public socket with 1011.
        spawn_connection_task(
            "test panicking connection task",
            Rc::downgrade(&state),
            sink,
            async {
                panic!("synthetic connection task failure");
            },
        );

        let client_codec = ntex_ws::Codec::new().set_client_mode();
        let frame = hive_router::tokio::time::timeout(
            Duration::from_secs(5),
            client_io.recv(&client_codec),
        )
        .await
        .expect("panicking connection task must send a close frame")
        .expect("client codec should decode the close frame")
        .expect("client should receive a close frame before EOF");
        let ws::Frame::Close(Some(reason)) = frame else {
            panic!("expected close frame 1011, got {frame:?}");
        };
        assert_eq!(u16::from(reason.code), 1011);
        assert_eq!(reason.description.as_deref(), Some("Internal server error"));
        assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
        assert!(state.borrow().operations.is_empty());
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
        drop((client_io, server_io));
    }

    fn next_message(id: &str, state: &SharedConnectionState) -> Value {
        serde_json::from_str(
            &public_server_message(
                json!({"id": id, "type": "next", "payload": {"data": {"value": 1}}})
                    .to_string()
                    .as_bytes(),
                state,
            )
            .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn duplicate_id_closes_before_validation_or_other_operation_errors() {
        for (query, at_capacity, cooling_down, exhausted) in [
            (Some("subscription {"), false, false, false),
            (
                Some("query A { value } subscription B { changed }"),
                false,
                false,
                false,
            ),
            (None, false, false, false),
            (Some("subscription { changed }"), true, false, false),
            (Some("subscription { changed }"), false, true, false),
            (Some("subscription { changed }"), false, false, true),
        ] {
            let mut gateway = test_gateway();
            if at_capacity {
                Arc::get_mut(&mut gateway)
                    .unwrap()
                    .config
                    .max_operations_per_connection = 4;
            }
            let state = operation_test_state(gateway.clone());
            // Reproduce a live subscription before sending the duplicate.
            assert_eq!(next_message("sub", &state)["type"], "next");
            if cooling_down {
                gateway.internal.continuity.lost();
            }
            if exhausted {
                state.borrow_mut().next_operation = u64::MAX;
            }
            let mut duplicate = json!({"type": "subscribe", "id": "sub", "payload": {}});
            if let Some(query) = query {
                duplicate["payload"]["query"] = json!(query);
            }
            let result = futures::executor::block_on(forward_subscribe(duplicate, state.clone()));
            let Some(ws::Message::Close(Some(reason))) = result else {
                panic!("duplicate must close with 4409, even for {query:?}: {result:?}");
            };
            assert_eq!(u16::from(reason.code), 4409);
            assert_eq!(
                reason.description.as_deref(),
                Some("Subscriber already exists")
            );
            assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
            assert!(state.borrow().operations.is_empty());
            assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
            for kind in ["next", "error", "complete"] {
                let late = json!({"id": "sub", "type": kind});
                assert!(
                    public_server_message(late.to_string().as_bytes(), &state).is_none(),
                    "late {kind} after duplicate close"
                );
            }
        }
    }

    #[test]
    fn bounded_queue_overflow_only_retires_the_losing_subscription() {
        let gateway = test_gateway();
        let state = operation_test_state(gateway.clone());
        let other = operation_test_state(gateway.clone());
        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(1);
        for _ in 0..2 {
            let frame = InternalFrame::Frame(ws::Frame::Text(
                json!({"id": "sub", "type": "next"}).to_string().into(),
            ));
            assert!(enqueue_subscription_frame(&tx, frame, None, &state).is_none());
        }
        assert!(state.borrow().operations["sub"].lost);
        assert_eq!(
            gateway.internal.continuity.epoch(),
            0,
            "local overflow must not publish runtime loss"
        );
        assert_eq!(next_message("sub", &state), continuity_error("sub"));
        for id in ["sibling", "query", "mutation"] {
            assert_eq!(next_message(id, &state)["type"], "next");
        }
        for id in ["sub", "sibling", "query", "mutation"] {
            assert_eq!(next_message(id, &other)["type"], "next");
        }
        for id in ["query", "mutation"] {
            let frame = InternalFrame::Frame(ws::Frame::Text(
                json!({"id": id, "type": "next"}).to_string().into(),
            ));
            assert!(
                enqueue_subscription_frame(&tx, frame, None, &state).is_some(),
                "one-shot results bypass a full subscription queue"
            );
        }
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn connection_pressure_spares_one_shots_and_other_connections() {
        let gateway = test_gateway();
        let state = operation_test_state(gateway.clone());
        let other = operation_test_state(gateway.clone());
        state.borrow_mut().lose_connection_subscriptions();
        for id in ["sub", "sibling"] {
            assert_eq!(next_message(id, &state), continuity_error(id));
        }
        for id in ["query", "mutation"] {
            assert_eq!(next_message(id, &state)["type"], "next");
        }
        for id in ["sub", "sibling", "query", "mutation"] {
            assert_eq!(next_message(id, &other)["type"], "next");
        }
        assert_eq!(gateway.internal.continuity.epoch(), 0);
    }

    #[test]
    fn hive_fallback_only_retires_subscriptions_on_each_connection() {
        let gateway = test_gateway();
        let states = [
            operation_test_state(gateway.clone()),
            operation_test_state(gateway.clone()),
        ];
        gateway.internal.continuity.lost();
        for state in states {
            for id in ["sub", "sibling"] {
                assert_eq!(next_message(id, &state), continuity_error(id));
            }
            for id in ["query", "mutation"] {
                assert_eq!(next_message(id, &state)["type"], "next");
                let complete: Value = serde_json::from_str(
                    &public_server_message(
                        json!({"id": id, "type": "complete"}).to_string().as_bytes(),
                        &state,
                    )
                    .unwrap(),
                )
                .unwrap();
                assert_eq!(complete["type"], "complete");
            }
        }
    }

    #[test]
    fn operation_selection_uses_ast_and_operation_name() {
        let query = "fragment S on Query { value } subscription Watch { changed } query Read { ...S } mutation Write { update }";
        for (name, expected) in [("Watch", true), ("Read", false), ("Write", false)] {
            assert_eq!(
                selected_subscription(
                    &json!({"payload": {"query": query, "operationName": name}}),
                    DocumentLimits::default(),
                    None,
                ),
                Ok(expected)
            );
        }
        assert_eq!(
            selected_subscription(
                &json!({"payload": {"query": query}}),
                DocumentLimits::default(),
                None,
            ),
            Err(AMBIGUOUS_OPERATION)
        );
        assert_eq!(
            selected_subscription(
                &json!({"payload": {"query": "{ value }"}}),
                DocumentLimits::default(),
                None,
            ),
            Ok(false)
        );
        // Nested list types parse, and the parser's own nesting limit refuses
        // the document beyond it.
        let list_type = |levels: usize| {
            format!(
                "subscription ($value: {}Int{}) {{ changed(value: $value) }}",
                "[".repeat(levels),
                "]".repeat(levels)
            )
        };
        for (levels, expected) in [
            (1, Ok(true)),
            (40, Ok(true)),
            (60, Err(AMBIGUOUS_OPERATION)),
        ] {
            assert_eq!(
                selected_subscription(
                    &json!({"payload": {"query": list_type(levels)}}),
                    DocumentLimits::default(),
                    None,
                ),
                expected,
                "{levels} list levels"
            );
        }
        // Fragment spreads count towards the document nesting limit.
        let mut chained = String::from("subscription { ...F0 }");
        for index in 0..300 {
            chained.push_str(&format!(
                " fragment F{index} on Subscription {{ ...F{} }}",
                index + 1
            ));
        }
        chained.push_str(" fragment F300 on Subscription { changed }");
        assert_eq!(
            selected_subscription(
                &json!({"payload": {"query": chained}}),
                DocumentLimits::default(),
                None,
            ),
            Err((
                "GraphQL operation exceeds the nesting limit",
                "OPERATION_LIMIT_EXCEEDED"
            ))
        );
    }

    #[test]
    fn operation_selection_refuses_costly_operations_against_the_schema() {
        let sdl = "type Query { item: Item } type Subscription { itemChanged: Item } \
                   interface Item { id: ID! related: Item } \
                   type Book implements Item { id: ID! related: Item } \
                   type Film implements Item { id: ID! related: Item } \
                   type Song implements Item { id: ID! related: Item }";
        let subgraph = crate::federation::CandidateSubgraph::new(
            "library",
            "http://127.0.0.1:4200/graphql",
            sdl,
        );
        let graph = crate::federation::build_active_graph(&[subgraph], 1).unwrap();
        // Selected for every type and for one of them, at each level.
        let item = |levels: usize| {
            (0..levels).fold("id".to_owned(), |inner, _| {
                format!("related {{ {inner} }} ... on Book {{ related {{ id }} }}")
            })
        };
        let schema = Some(&*graph.document_schema);
        for (kind, is_subscription) in [
            ("query { item", false),
            ("subscription { itemChanged", true),
        ] {
            let select = |levels| {
                let query = format!("{kind} {{ {} }} }}", item(levels));
                selected_subscription(
                    &json!({"payload": {"query": query}}),
                    DocumentLimits::default(),
                    schema,
                )
            };
            assert_eq!(select(3), Ok(is_subscription));
            assert_eq!(
                select(16),
                Err((
                    "GraphQL operation exceeds the size limit for expanded fragments",
                    "OPERATION_LIMIT_EXCEEDED"
                ))
            );
        }
    }

    #[test]
    fn terminal_error_releases_state_and_drops_late_frames_after_id_reuse() {
        assert_terminal_error(false);
    }

    #[test]
    fn continuity_loss_replaces_complete_and_drops_late_frames_after_id_reuse() {
        assert_terminal_error(true);
    }

    fn assert_terminal_error(continuity_lost: bool) {
        let gateway = SubscriptionGateway::new(
            SubscriptionConfig::default(),
            Arc::new(UnusedAuthentication),
            InternalSubscriptionEndpoint::generate().unwrap(),
            "127.0.0.1:12345".parse().unwrap(),
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = Rc::new(RefCell::new(ConnectionState {
            gateway: gateway.clone(),
            phase: ConnectionPhase::Ready,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations: BTreeMap::from([(
                "client".into(),
                Operation {
                    internal_id: "1".into(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            )]),
            internal_to_public: HashMap::from([("1".into(), "client".into())]),
            next_operation: 1,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            permit: None,
            authority: None,
            public_sink: None,
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }));
        gateway.add_operation();
        if continuity_lost {
            gateway.internal.continuity.lost();
        }
        let error = if continuity_lost {
            json!({"id": "1", "type": "complete"})
        } else {
            json!({"id": "1", "type": "error", "payload": []})
        };
        let forwarded: Value = serde_json::from_str(
            &public_server_message(error.to_string().as_bytes(), &state).unwrap(),
        )
        .unwrap();
        assert_eq!(forwarded["id"], "client");
        if continuity_lost {
            assert_eq!(forwarded, continuity_error("client"));
        } else {
            assert_eq!(forwarded["type"], "error");
        }
        assert!(state.borrow().operations.is_empty());
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);

        state.borrow_mut().insert_operation(
            "client".into(),
            Operation {
                internal_id: "2".into(),
                epoch: gateway.internal.continuity.epoch(),
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        for kind in ["next", "error", "complete"] {
            let late = json!({"id": "1", "type": kind});
            assert!(public_server_message(late.to_string().as_bytes(), &state).is_none());
        }
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 1);
        let complete = json!({"id": "2", "type": "complete"});
        let forwarded: Value = serde_json::from_str(
            &public_server_message(complete.to_string().as_bytes(), &state).unwrap(),
        )
        .unwrap();
        assert_eq!(forwarded["type"], "complete");
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
    }

    #[test]
    fn connection_init_accepts_only_one_string_bearer_location() {
        let top = json!({
            "type": "connection_init",
            "payload": {"Authorization": "Bearer token"}
        });
        assert_eq!(connection_init_authorization(&top), Some("Bearer token"));
        let nested = json!({
            "type": "connection_init",
            "payload": {"headers": {"authorization": "Bearer nested"}}
        });
        assert_eq!(
            connection_init_authorization(&nested),
            Some("Bearer nested")
        );
        assert!(
            connection_init_authorization(&json!({
                "type": "connection_init",
                "payload": {"authorization": 7}
            }))
            .is_none()
        );
        assert!(
            connection_init_authorization(&json!({
                "type": "connection_init",
                "payload": {
                    "authorization": "Bearer one",
                    "Authorization": "Bearer two"
                }
            }))
            .is_none()
        );
    }

    #[test]
    fn internal_endpoint_is_random_and_redacted() {
        let first = InternalSubscriptionEndpoint::generate().unwrap();
        let second = InternalSubscriptionEndpoint::generate().unwrap();
        assert_ne!(first.path, second.path);
        assert!(first.authorizes("/graphql", None));
        assert!(!first.authorizes(&first.path, None));
        assert!(first.authorizes(&first.path, Some(&first.secret)));
        let debug = format!("{first:?}");
        assert!(!debug.contains(&first.secret));
        assert!(!debug.contains(&first.path));
    }

    #[test]
    fn promotion_moves_one_connection_between_gauges_without_double_counting() {
        let gateway = test_gateway();
        let snapshot = || gateway.metrics.snapshot();
        let pending = gateway.try_reserve_pending_connection().unwrap();
        assert_eq!(snapshot().pending_websocket_connections(), 1);
        assert_eq!(snapshot().active_websocket_connections(), 0);
        let mut slot = Some(pending);
        let authenticated = gateway.try_reserve_connection().unwrap();
        assert_eq!(
            snapshot().active_websocket_connections(),
            1,
            "authenticated sockets are counted only in the active gauge"
        );
        assert_eq!(snapshot().pending_websocket_connections(), 1);
        slot.replace(authenticated);
        assert_eq!(snapshot().pending_websocket_connections(), 0);
        assert_eq!(snapshot().active_websocket_connections(), 1);
        drop(slot);
        assert_eq!(snapshot().pending_websocket_connections(), 0);
        assert_eq!(snapshot().active_websocket_connections(), 0);
    }

    #[test]
    fn internal_endpoint_path_reveals_nothing_about_its_secret() {
        let endpoint = InternalSubscriptionEndpoint::generate().unwrap();
        let segment = endpoint
            .path
            .strip_prefix("/_graphql-orm-router/")
            .and_then(|rest| rest.strip_suffix("/websocket"))
            .unwrap();
        assert_eq!(segment.len(), 32);
        for window in 12..=segment.len() {
            for start in 0..=segment.len() - window {
                assert!(
                    !endpoint.secret.contains(&segment[start..start + window]),
                    "the private path must be independent of the secret"
                );
            }
        }
        let wrong_length = &endpoint.secret[..endpoint.secret.len() - 1];
        assert!(!endpoint.authorizes(&endpoint.path, Some(wrong_length)));
        let mut flipped = endpoint.secret.clone().into_bytes();
        flipped[0] = if flipped[0] == b'0' { b'1' } else { b'0' };
        assert!(!endpoint.authorizes(&endpoint.path, Some(std::str::from_utf8(&flipped).unwrap())));
        assert!(!endpoint.authorizes(&endpoint.path, Some(segment)));
        assert!(endpoint.authorizes(&endpoint.path, Some(&endpoint.secret)));
    }

    struct FixedSink(bool);

    impl ControlSink for FixedSink {
        fn send_control(&self, _: ws::Message) -> impl std::future::Future<Output = bool> {
            std::future::ready(self.0)
        }
    }

    #[ntex::test]
    async fn failed_best_effort_sends_are_counted() {
        let metrics = RouterMetrics::default();
        send_best_effort(&FixedSink(true), close_message(1000, "done"), &metrics).await;
        assert_eq!(metrics.snapshot().websocket_send_failures_total(), 0);
        for _ in 0..2 {
            send_best_effort(&FixedSink(false), close_message(1000, "gone"), &metrics).await;
        }
        assert_eq!(metrics.snapshot().websocket_send_failures_total(), 2);
    }

    #[test]
    fn projection_trim_matches_the_reserialising_reference() {
        let message = || {
            let mut variables = serde_json::Map::new();
            for index in 0..40 {
                variables.insert(format!("v{index:02}"), json!(format!("value-{index}")));
            }
            variables.insert("quo\"te".to_owned(), json!("needs \"escaping\""));
            variables.insert(
                "multibyte".to_owned(),
                json!("\u{fc}mlaut \u{20ac} \u{1f600}"),
            );
            variables.insert("control".to_owned(), json!("line\nbreak\u{1}"));
            variables.insert("unicode\u{e9}".to_owned(), json!(12.5));
            variables.insert("flag".to_owned(), json!(true));
            variables.insert("nothing".to_owned(), Value::Null);
            json!({
                "id": "operation",
                "type": "subscribe",
                "payload": {
                    "query": "subscription { event }",
                    "variables": variables,
                    "extensions": {"client": true}
                }
            })
        };
        // The old algorithm: re-serialise after every removed entry.
        let reference = |limit: usize| {
            let mut value = message();
            encode_operation_variables(&mut value, usize::MAX, false);
            while value.to_string().len() > limit {
                let extensions = value["payload"]["extensions"].as_object_mut().unwrap();
                let Some(projected) = extensions
                    .get_mut(INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION)
                    .and_then(Value::as_object_mut)
                else {
                    break;
                };
                let Some(name) = projected.keys().next_back().cloned() else {
                    extensions.remove(INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION);
                    break;
                };
                projected.remove(&name);
            }
            value
        };
        let full = {
            let mut value = message();
            encode_operation_variables(&mut value, usize::MAX, false).len()
        };
        for limit in (0..=full + 2).step_by(7).chain([full, full - 1, 1]) {
            let mut trimmed = message();
            let encoded = encode_operation_variables(&mut trimmed, limit, false);
            let expected = reference(limit);
            assert_eq!(trimmed, expected, "limit {limit}");
            // Compare the exact serialized bytes sent to the private endpoint.
            assert_eq!(
                encoded.into_bytes(),
                expected.to_string().into_bytes(),
                "limit {limit}"
            );
        }
    }

    #[test]
    fn subscription_gateway_replaces_reserved_metadata_with_bounded_scalars() {
        let mut message = json!({
            "id": "operation",
            "type": "subscribe",
            "payload": {
                "query": "subscription ($Id: ID!) { event(id: $Id) }",
                "variables": {"Id": "actual"},
                "extensions": {
                    INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: {"Id": "spoofed"},
                    "client": true
                }
            }
        });

        encode_operation_variables(&mut message, 64 * 1024, false);

        assert_eq!(message["payload"]["variables"], json!({"Id": "actual"}));
        assert_eq!(
            message["payload"]["extensions"][INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION],
            json!({"Id": "actual"})
        );
        assert_eq!(message["payload"]["extensions"]["client"], true);
    }

    #[test]
    fn subscription_gateway_keeps_large_variable_payload_below_the_public_limit() {
        let mut message = json!({
            "id": "operation",
            "type": "subscribe",
            "payload": {
                "query": "subscription ($Content: String!) { event(content: $Content) }",
                "variables": {"Content": "x".repeat(48 * 1024)},
                "extensions": {
                    INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION: {"Content": "spoofed"}
                }
            }
        });
        let public_size = message.to_string().len();

        encode_operation_variables(&mut message, 64 * 1024, false);

        let internal_size = message.to_string().len();
        assert!(public_size < 64 * 1024);
        assert_eq!(
            message["payload"]["variables"]["Content"]
                .as_str()
                .unwrap()
                .len(),
            48 * 1024
        );
        assert!(
            message["payload"]["extensions"][INTERNAL_SUBSCRIPTION_VARIABLES_EXTENSION]
                .as_object()
                .is_some_and(serde_json::Map::is_empty)
        );
        assert!(internal_size < 64 * 1024);
    }

    #[test]
    fn connection_attempt_limiter_contains_churn_and_refills_gradually() {
        let start = Instant::now();
        let limiter = ConnectionAttemptLimiter::new_at(2, start);

        assert!(limiter.try_acquire_at(start));
        assert!(limiter.try_acquire_at(start));
        assert!(!limiter.try_acquire_at(start));
        assert!(limiter.try_acquire_at(start + std::time::Duration::from_millis(500)));
        assert!(!limiter.try_acquire_at(start + std::time::Duration::from_millis(500)));
        assert!(limiter.try_acquire_at(start + std::time::Duration::from_secs(1)));
    }

    #[ntex::test]
    async fn connection_token_map_cleans_up_on_take_drop_failed_connect_and_cancel() {
        let endpoint = InternalSubscriptionEndpoint::generate().unwrap();
        assert_eq!(endpoint.pending_connection_count(), 0);

        // Single-use take empties the map and rejects reuse.
        let (token, _slot, guard) = endpoint.register_connection_for_test();
        assert_eq!(endpoint.pending_connection_count(), 1);
        assert!(endpoint.take_connection(&token).is_some());
        assert_eq!(endpoint.pending_connection_count(), 0);
        assert!(endpoint.take_connection(&token).is_none());
        drop(guard);
        assert_eq!(endpoint.pending_connection_count(), 0);

        // Dropping the guard without taking cleans up the pending entry.
        let (_token, _slot, guard) = endpoint.register_connection_for_test();
        assert_eq!(endpoint.pending_connection_count(), 1);
        drop(guard);
        assert_eq!(endpoint.pending_connection_count(), 0);

        // Helper to build a dummy PublicWsSink backed by an in-memory ntex IoTest pair.
        let dummy_public_sink = || {
            let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
            let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
            PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new())
        };

        // Failed connect against a bound-but-not-listening loopback socket must
        // clean up the token map. Holding the socket reserves the port so no
        // parallel test can reuse it; on Linux connections are refused at once
        // and on macOS/BSD they time out at connection_init_timeout.
        let _closed_socket = {
            let socket = hive_router::tokio::net::TcpSocket::new_v4().unwrap();
            socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
            socket
        };
        let closed_port = _closed_socket.local_addr().unwrap();
        let failing_gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_connection_init_timeout(Duration::from_millis(200)),
            Arc::new(UnusedAuthentication),
            endpoint.clone(),
            closed_port,
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = operation_test_state(failing_gateway.clone());
        let result =
            connect_internal(&failing_gateway, "bearer-token", dummy_public_sink(), state).await;
        assert!(result.is_err(), "connect to closed port must fail");
        assert_eq!(
            endpoint.pending_connection_count(),
            0,
            "failed connect must remove its pending connection token"
        );

        // Cancelled connect against a silent TCP listener must also clean up the token map.
        let silent_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let silent_addr = silent_listener.local_addr().unwrap();
        let hanging_gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_connection_init_timeout(Duration::from_secs(5)),
            Arc::new(UnusedAuthentication),
            endpoint.clone(),
            silent_addr,
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = operation_test_state(hanging_gateway.clone());
        // Drop the connect future only once it has registered its pending token
        // and stalled on the silent peer. The deadline only stops a hung run.
        let registered = async {
            while endpoint.pending_connection_count() == 0 {
                hive_router::tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        hive_router::tokio::time::timeout(Duration::from_secs(10), async {
            hive_router::tokio::select! {
                biased;
                result = connect_internal(&hanging_gateway, "bearer-token", dummy_public_sink(), state) => {
                    panic!("silent peer should stall handshake, got {result:?}");
                }
                () = registered => {}
            }
        })
        .await
        .expect("connect_internal should register its pending token while stalled");
        assert_eq!(
            endpoint.pending_connection_count(),
            0,
            "cancelled connect must drop its PendingConnectionGuard and clear the map"
        );
        drop(silent_listener);
    }

    /// A private endpoint that finishes one WebSocket handshake only when told
    /// to, then reports whether the router closes that connection.
    struct HeldPrivateEndpoint {
        address: SocketAddr,
        requested: hive_router::tokio::sync::oneshot::Receiver<()>,
        accept: std::sync::mpsc::Sender<()>,
        closed: hive_router::tokio::sync::oneshot::Receiver<bool>,
    }

    impl HeldPrivateEndpoint {
        fn start() -> Self {
            use std::io::{BufRead as _, BufReader, Read as _, Write as _};

            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (requested_tx, requested) = hive_router::tokio::sync::oneshot::channel();
            let (accept, accept_rx) = std::sync::mpsc::channel();
            let (closed_tx, closed) = hive_router::tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut key = None;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line.trim_end().is_empty() {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("sec-websocket-key")
                    {
                        key = Some(value.trim().to_owned());
                    }
                }
                requested_tx.send(()).unwrap();
                accept_rx.recv().unwrap();
                let accept = ntex_ws::hash_key(key.unwrap().as_bytes()).unwrap();
                // The router may have dropped the connection already.
                let _ = write!(
                    stream,
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                     Connection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\
                     Sec-WebSocket-Protocol: {GRAPHQL_TRANSPORT_WS}\r\n\r\n"
                );
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let ended = match reader.read_to_end(&mut Vec::new()) {
                    Ok(_) => true,
                    Err(error) => error.kind() == io::ErrorKind::ConnectionReset,
                };
                let _ = closed_tx.send(ended);
            });
            Self {
                address,
                requested,
                accept,
                closed,
            }
        }
    }

    #[ntex::test]
    async fn closes_the_private_connection_when_the_client_disconnects_during_setup() {
        #[derive(Debug)]
        struct AcceptingAuthentication;

        impl AuthenticationProvider for AcceptingAuthentication {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }
        }

        // A client text frame with an all-zero mask.
        fn client_text(message: &Value) -> Vec<u8> {
            let payload = message.to_string();
            let length = u8::try_from(payload.len()).unwrap();
            assert!(length < 126);
            let mut frame = vec![0x81, 0x80 | length, 0, 0, 0, 0];
            frame.extend_from_slice(payload.as_bytes());
            frame
        }

        let limit = Duration::from_secs(10);
        // The public connection ends either in its transport or by a refusal.
        for refused in [false, true] {
            let private = HeldPrivateEndpoint::start();
            let endpoint = InternalSubscriptionEndpoint::generate().unwrap();
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                Arc::new(AcceptingAuthentication),
                endpoint.clone(),
                private.address,
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );

            let (client, server) = hive_router::ntex::io::testing::IoTest::create();
            client.remote_buffer_cap(64 * 1024);
            let io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
            let codec = ntex_ws::Codec::new();
            let service = create_connection_service(
                PublicWsSink::new(io.get_ref(), codec.clone()),
                gateway.clone(),
                gateway.try_reserve_pending_connection().unwrap(),
                true,
            )
            .await;
            rt::spawn(async move {
                let _ = Dispatcher::new(io, codec, Pipeline::new((), service)).await;
            });

            client.write(client_text(&json!({
                "type": "connection_init",
                "payload": {"authorization": "Bearer token"}
            })));
            hive_router::tokio::time::timeout(limit, private.requested)
                .await
                .expect("the router should open its private connection")
                .unwrap();
            assert_eq!(gateway.active_connections.load(Ordering::Acquire), 1);

            if refused {
                client.write(client_text(&json!({"type": "subscribe", "id": "1"})));
            } else {
                client.close().await;
            }
            hive_router::tokio::time::timeout(limit, async {
                while gateway.active_connections.load(Ordering::Acquire) != 0 {
                    hive_router::tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the public connection should end");

            private.accept.send(()).unwrap();
            let closed = hive_router::tokio::time::timeout(limit, private.closed)
                .await
                .expect("the private endpoint should report")
                .unwrap();
            assert!(
                closed,
                "the private connection stayed open (refused: {refused})"
            );
            assert_eq!(endpoint.pending_connection_count(), 0);
        }
    }

    #[ntex::test]
    async fn expiry_timer_ends_with_its_connection() {
        let state = operation_test_state(test_gateway());
        let (client, server) = hive_router::ntex::io::testing::IoTest::create();
        let io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let now = SystemTime::now();
        spawn_expiry(
            Rc::downgrade(&state),
            PublicWsSink::new(io.get_ref(), ntex_ws::Codec::new()),
            now + Duration::from_secs(3_600),
            now,
        );
        hive_router::tokio::time::sleep(Duration::from_millis(10)).await;
        assert_ne!(Rc::weak_count(&state), 0);

        drop((client, io));
        hive_router::tokio::time::timeout(Duration::from_secs(5), async {
            while Rc::weak_count(&state) != 0 {
                hive_router::tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the timer should end when the connection does");
    }

    #[ntex::test]
    async fn handoff_timeout_fails_subscribe_closed_and_frees_gate() {
        let endpoint = InternalSubscriptionEndpoint::generate().unwrap();
        let private_path = endpoint.path.clone();
        let expected_secret = endpoint.secret.clone();
        let server_endpoint = endpoint.clone();
        let (frame_tx, mut frame_rx) = hive_router::tokio::sync::mpsc::unbounded_channel::<Value>();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = web::HttpServer::new(async move |()| {
            let private_path = private_path.clone();
            let expected_secret = expected_secret.clone();
            let server_endpoint = server_endpoint.clone();
            let frame_tx = frame_tx.clone();
            web::App::<()>::new().route(
                private_path.as_str(),
                web::get().to(move |req: HttpRequest| {
                    let expected_secret = expected_secret.clone();
                    let server_endpoint = server_endpoint.clone();
                    let frame_tx = frame_tx.clone();
                    async move {
                        let secret_ok = req
                            .headers()
                            .get(INTERNAL_SUBSCRIPTION_HEADER)
                            .and_then(|v| v.to_str().ok())
                            == Some(expected_secret.as_str());
                        assert!(secret_ok, "bridge must present internal secret");
                        let token = req
                            .headers()
                            .get(INTERNAL_SUBSCRIPTION_CONNECTION_HEADER)
                            .and_then(|v| v.to_str().ok())
                            .expect("bridge must present connection token");
                        let slot = server_endpoint
                            .take_connection(token)
                            .expect("connection token must be registered and single-use");
                        // Hold the slot without calling `take()` to simulate a
                        // stalled Hive handoff that never reaches `on_graphql_params`.
                        let res = ntex_ws::handshake(req.head())
                            .unwrap()
                            .set_header(header::SEC_WEBSOCKET_PROTOCOL, GRAPHQL_TRANSPORT_WS)
                            .build()
                            .into_parts()
                            .0;
                        let (io, h1_codec) = req.head().take_io().unwrap();
                        io.encode(h1::Message::Item((res, BodySize::Empty)), &h1_codec)
                            .unwrap();
                        let codec = ntex_ws::Codec::new();
                        let sink = io.get_ref();
                        let ack_codec = codec.clone();
                        rt::spawn(async move {
                            let _held_slot = slot;
                            let _ = Dispatcher::new(
                                io,
                                codec,
                                Pipeline::new(
                                    (),
                                    fn_service(move |item: DispatchItem<ntex_ws::Codec>| {
                                        let frame_tx = frame_tx.clone();
                                        let sink = sink.clone();
                                        let ack_codec = ack_codec.clone();
                                        async move {
                                            if let DispatchItem::Item(ws::Frame::Text(bytes)) = item
                                                && let Ok(msg) =
                                                    serde_json::from_slice::<Value>(&bytes)
                                            {
                                                let is_init = msg["type"] == "connection_init";
                                                let _ = frame_tx.send(msg);
                                                if is_init {
                                                    let _ = sink.encode(
                                                        ws::Message::Text(
                                                            json!({"type": "connection_ack"})
                                                                .to_string()
                                                                .into(),
                                                        ),
                                                        &ack_codec,
                                                    );
                                                }
                                            }
                                            Ok::<
                                                Option<ws::Message>,
                                                ntex_ws::error::WsError<io::Error>,
                                            >(None)
                                        }
                                    }),
                                ),
                            )
                            .await;
                        });
                        HttpResponse::new(StatusCode::OK)
                    }
                }),
            )
        })
        .workers(1)
        .listen(listener, SharedCfg::default())
        .unwrap()
        .run();

        // The same setting bounds the private handshake, which runs in real time
        // against another thread, so it must not be short here.
        let handoff_timeout = Duration::from_secs(30);
        let gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_connection_init_timeout(handoff_timeout),
            Arc::new(UnusedAuthentication),
            endpoint.clone(),
            addr,
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );

        let (public_client, _public_peer) = hive_router::ntex::io::testing::IoTest::create();
        let public_io = hive_router::ntex::io::Io::new(public_client, SharedCfg::default());
        let external_sink = PublicWsSink::new(public_io.get_ref(), ntex_ws::Codec::new());

        let state = Rc::new(RefCell::new(ConnectionState {
            gateway: gateway.clone(),
            phase: ConnectionPhase::Connecting,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations: BTreeMap::new(),
            internal_to_public: HashMap::new(),
            next_operation: 0,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            permit: None,
            authority: None,
            public_sink: Some(external_sink.clone()),
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }));

        connect_internal(&gateway, "bearer-token", external_sink, state.clone())
            .await
            .expect("mock private WS connect should succeed");
        assert_eq!(
            endpoint.pending_connection_count(),
            0,
            "successful connect must leave token map empty"
        );

        let init = hive_router::tokio::time::timeout(Duration::from_secs(10), frame_rx.recv())
            .await
            .expect("init frame timeout")
            .expect("init frame");
        assert_eq!(init["type"], "connection_init");
        // Wait for `connection_ack` to flip the connection phase to Ready.
        hive_router::tokio::time::timeout(Duration::from_secs(10), async {
            while state.borrow().phase != ConnectionPhase::Ready {
                hive_router::tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("connection_ack should advance phase to Ready");
        assert_eq!(state.borrow().phase, ConnectionPhase::Ready);

        let mut subscribe = std::pin::pin!(forward_subscribe(
            json!({
                "id": "stalled-sub",
                "type": "subscribe",
                "payload": {"query": "subscription { changed }"}
            }),
            state.clone(),
        ));
        let forwarded_sub = hive_router::tokio::select! {
            biased;
            reply = &mut subscribe => panic!("the handoff ended before its timeout: {reply:?}"),
            frame = hive_router::tokio::time::timeout(Duration::from_secs(10), frame_rx.recv()) => {
                frame.unwrap().unwrap()
            }
        };
        assert_eq!(forwarded_sub["type"], "subscribe");

        // The frame is out and only the handoff timer is left. Step the clock
        // over it: waiting for a paused clock to jump on its own takes the real
        // time whenever the runtime has blocking work.
        assert!(futures::poll!(&mut subscribe).is_pending());
        hive_router::tokio::time::pause();
        hive_router::tokio::time::advance(handoff_timeout / 2).await;
        assert!(
            futures::poll!(&mut subscribe).is_pending(),
            "the handoff ended before its timeout"
        );
        hive_router::tokio::time::advance(handoff_timeout / 2).await;
        hive_router::tokio::time::resume();
        let reply = hive_router::tokio::time::timeout(Duration::from_secs(10), subscribe)
            .await
            .expect("a stalled handoff must end at its timeout");
        let Some(ws::Message::Text(text)) = reply else {
            panic!("timed-out handoff must return a terminal error frame: {reply:?}");
        };
        let error: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(error, continuity_error("stalled-sub"));
        assert!(
            state.borrow().operations.is_empty(),
            "timed-out operation slot must be cleared"
        );
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
        assert!(
            state
                .borrow()
                .connection_continuity
                .as_ref()
                .unwrap()
                .take()
                .is_none(),
            "pending continuity slot must be cleared after timeout"
        );
        assert!(
            state.borrow().subscribe_gate.try_lock().is_ok(),
            "subscribe gate must be released after handoff timeout"
        );

        let forwarded_complete =
            hive_router::tokio::time::timeout(Duration::from_secs(10), frame_rx.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(forwarded_complete["type"], "complete");
        assert_eq!(forwarded_complete["id"], forwarded_sub["id"]);

        state.borrow_mut().terminate_and_close_internal();
        drop(state);
        server.stop(false).await;
        assert_eq!(
            endpoint.pending_connection_count(),
            0,
            "bridge drop must leave token map empty"
        );
    }

    #[ntex::test]
    async fn pending_subscribe_cancels_on_complete_allows_reuse_and_rejects_duplicate() {
        let gateway = test_gateway();
        let state = Rc::new(RefCell::new(ConnectionState {
            gateway: gateway.clone(),
            phase: ConnectionPhase::Ready,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations: BTreeMap::new(),
            internal_to_public: HashMap::new(),
            next_operation: 0,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            permit: None,
            authority: None,
            public_sink: None,
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }));

        // Hold the gate so queued subscribes wait before entering the critical section.
        let gate = state.borrow().subscribe_gate.clone();
        let held = gate.lock().await;

        let mut first_b = Box::pin(forward_subscribe(
            json!({
                "id": "b",
                "type": "subscribe",
                "payload": {"query": "subscription { changed }"}
            }),
            state.clone(),
        ));
        assert!(futures::poll!(&mut first_b).is_pending());
        assert!(state.borrow().pending_subscribes.contains_key("b"));

        // Duplicate while pending closes immediately with 4409 without waiting for the gate.
        let duplicate_state = state.clone();
        let dup_reply = forward_subscribe(
            json!({
                "id": "b",
                "type": "subscribe",
                "payload": {"query": "subscription { changed }"}
            }),
            duplicate_state,
        )
        .await;
        let Some(ws::Message::Close(Some(reason))) = dup_reply else {
            panic!("duplicate pending ID must close with 4409: {dup_reply:?}");
        };
        assert_eq!(u16::from(reason.code), 4409);
        drop(held);
        assert!(first_b.await.is_none());

        // On a fresh Ready connection, `subscribe b`, `complete b`, `subscribe b`
        // cancels the first queued subscribe and admits the second once the gate opens.
        let state = Rc::new(RefCell::new(ConnectionState {
            gateway: gateway.clone(),
            phase: ConnectionPhase::Ready,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations: BTreeMap::new(),
            internal_to_public: HashMap::new(),
            next_operation: 0,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            permit: None,
            authority: None,
            public_sink: None,
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }));
        let gate = state.borrow().subscribe_gate.clone();
        let held = gate.lock().await;

        let mut first_b = Box::pin(forward_subscribe(
            json!({
                "id": "b",
                "type": "subscribe",
                "payload": {"query": "subscription { changed }"}
            }),
            state.clone(),
        ));
        assert!(futures::poll!(&mut first_b).is_pending());

        // Pipelined complete removes the pending reservation immediately.
        assert!(
            forward_complete(json!({"id": "b", "type": "complete"}), state.clone())
                .await
                .is_none()
        );
        assert!(!state.borrow().pending_subscribes.contains_key("b"));

        // Reusing ID "b" right after complete queues with a fresh pending sequence.
        let mut second_b = Box::pin(forward_subscribe(
            json!({
                "id": "b",
                "type": "subscribe",
                "payload": {"query": "invalid {"}
            }),
            state.clone(),
        ));
        assert!(futures::poll!(&mut second_b).is_pending());

        drop(held);
        assert!(
            first_b.await.is_none(),
            "cancelled subscribe must emit nothing when it reaches the gate"
        );
        let Some(ws::Message::Text(text)) = second_b.await else {
            panic!("reused ID after complete must be processed normally");
        };
        let second_error: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(second_error["id"], "b");
        assert_eq!(
            second_error["payload"][0]["extensions"]["code"],
            "GRAPHQL_VALIDATION_FAILED"
        );
        assert!(state.borrow().operations.is_empty());
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
    }

    #[test]
    fn shared_authority_monitor_wakes_all_subscribers_immediately_and_exits_when_idle() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
            watch_enters: hive_router::tokio::sync::watch::Sender<usize>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                let watch_enters = self.watch_enters.clone();
                Some(Box::pin(async move {
                    watch_enters.send_modify(|count| *count += 1);
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let (watch_enters, mut watch_rx) = hive_router::tokio::sync::watch::channel(0_usize);
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
                watch_enters,
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );

            let (mut rx1, monitor) = gateway.subscribe_authority_watch_with_handle();
            let monitor = monitor.expect("first subscriber must spawn monitor");
            let mut rx2 = gateway.subscribe_authority_watch();
            let mut rx3 = gateway.subscribe_authority_watch();
            assert!(gateway.authority_watch_started());

            // Wait until the monitor has entered its select! wait on push changes.
            hive_router::tokio::time::timeout(
                Duration::from_secs(5),
                watch_rx.wait_for(|&count| count >= 1),
            )
            .await
            .expect("monitor should enter push wait")
            .expect("watch_enters channel must stay open");
            let started = hive_router::tokio::time::Instant::now();
            provider.generation.store(2, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);

            // All subscribers wake via push notification before AUTHORITY_GENERATION_POLL (500 ms).
            for rx in [&mut rx1, &mut rx2, &mut rx3] {
                hive_router::tokio::time::timeout(Duration::from_secs(5), rx.changed())
                    .await
                    .expect("shared watch must wake all subscribers immediately")
                    .expect("watch channel must remain open");
            }
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "push wakeups must not wait for AUTHORITY_GENERATION_POLL, elapsed={:?}",
                started.elapsed()
            );

            // Dropping all receivers lets the single monitor exit cleanly, and a
            // subsequent subscriber restarts it cleanly.
            drop((rx1, rx2, rx3));
            hive_router::tokio::time::timeout(Duration::from_secs(5), monitor)
                .await
                .expect("monitor should exit promptly once all receivers drop")
                .expect("monitor must not panic");
            assert!(!gateway.authority_watch_started());

            // Record the watch-enter count after the first monitor exits so the
            // second phase waits for the restarted monitor's own push registration.
            let before_restart = *watch_rx.borrow_and_update();
            let mut rx4 = gateway.subscribe_authority_watch();
            assert!(gateway.authority_watch_started());
            hive_router::tokio::time::timeout(
                Duration::from_secs(5),
                watch_rx.wait_for(|&count| count > before_restart),
            )
            .await
            .expect("restarted monitor should enter push wait")
            .expect("watch_enters channel must stay open");
            let started = hive_router::tokio::time::Instant::now();
            provider.generation.store(3, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);
            hive_router::tokio::time::timeout(Duration::from_secs(5), rx4.changed())
                .await
                .expect("restarted monitor must wake new subscriber immediately")
                .expect("watch channel must remain open");
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "restarted monitor must wake via push, elapsed={:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn shared_authority_monitor_catches_rotation_before_first_poll() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                Some(Box::pin(async move {
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None, crate::drain::Drain::default());

            // Subscribe at generation 1, record generation 1, and rotate to 2 +
            // notify BEFORE yielding so the spawned monitor has not been polled yet.
            let mut rx = gateway.subscribe_authority_watch();
            assert_eq!(provider.verification_generation(), Some(1));
            let started = hive_router::tokio::time::Instant::now();
            provider.generation.store(2, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);

            hive_router::tokio::time::timeout(Duration::from_secs(5), rx.changed())
                .await
                .expect(
                    "subscriber must wake promptly for rotation committed before monitor first poll",
                )
                .expect("watch channel must remain open");
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "pre-poll rotation must wake immediately without polling fallback, elapsed={:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn shared_authority_monitor_cancellation_resets_started_flag_and_allows_respawn() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
            watching: Arc<hive_router::tokio::sync::Notify>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                let watching = self.watching.clone();
                Some(Box::pin(async move {
                    watching.notify_one();
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let watching = Arc::new(hive_router::tokio::sync::Notify::new());
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
                watching: watching.clone(),
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );

            let (mut rx1, monitor) = gateway.subscribe_authority_watch_with_handle();
            let monitor = monitor.expect("first subscriber must spawn monitor");
            assert!(gateway.authority_watch_started());

            // Wait until the monitor enters its select! wait, then abort it to
            // simulate worker cancellation while a receiver is still open.
            hive_router::tokio::time::timeout(Duration::from_secs(5), watching.notified())
                .await
                .expect("monitor should enter push wait");
            monitor.abort();
            let _ = monitor.await;
            assert!(
                !gateway.authority_watch_started(),
                "cancelling the monitor task must clear authority_watch_state"
            );

            // A subsequent subscriber must respawn the monitor, and rotations must
            // wake both existing and new receivers.
            let (mut rx2, respawned) = gateway.subscribe_authority_watch_with_handle();
            assert!(
                respawned.is_some(),
                "subsequent subscriber must respawn monitor"
            );
            assert!(gateway.authority_watch_started());

            let started = hive_router::tokio::time::Instant::now();
            provider.generation.store(2, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);

            for rx in [&mut rx1, &mut rx2] {
                hive_router::tokio::time::timeout(Duration::from_secs(5), rx.changed())
                    .await
                    .expect("respawned monitor must deliver generation-change wakeups")
                    .expect("watch channel must remain open");
            }
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "respawned monitor must wake via push, elapsed={:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn shared_authority_monitor_respawn_wakes_existing_receivers_after_missed_rotation() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
            watching: Arc<hive_router::tokio::sync::Notify>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                let watching = self.watching.clone();
                Some(Box::pin(async move {
                    watching.notify_one();
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let watching = Arc::new(hive_router::tokio::sync::Notify::new());
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
                watching: watching.clone(),
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None, crate::drain::Drain::default());

            let (mut rx1, monitor) = gateway.subscribe_authority_watch_with_handle();
            let monitor = monitor.expect("first subscriber must spawn monitor");

            // Wait until the monitor enters its select! wait, then abort it
            // abnormally while `rx1` remains subscribed.
            hive_router::tokio::time::timeout(Duration::from_secs(5), watching.notified())
                .await
                .expect("monitor should enter push wait");
            monitor.abort();
            let _ = monitor.await;

            // Rotate while no monitor is running; `rx1` has not observed this yet.
            provider.generation.store(2, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);

            // A new socket subscribes and respawns the monitor. Even though the
            // respawned monitor observes generation 2 as its baseline, the
            // already-open receiver `rx1` must wake promptly so it re-checks its
            // recorded generation against current provider state.
            let started = hive_router::tokio::time::Instant::now();
            let (mut rx2, respawned) = gateway.subscribe_authority_watch_with_handle();
            assert!(
                respawned.is_some(),
                "subsequent subscriber must respawn monitor"
            );

            hive_router::tokio::time::timeout(Duration::from_secs(5), rx1.changed())
                .await
                .expect(
                    "respawning monitor while receivers exist must wake already-open receivers for missed rotations",
                )
                .expect("watch channel must remain open");
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "respawn wakeup must be immediate, elapsed={:?}",
                started.elapsed()
            );

            // The newly subscribed receiver starts at the current baseline and
            // wakes when a subsequent rotation occurs.
            assert!(
                !rx2.has_changed().expect("watch channel must remain open"),
                "new receiver should not spuriously wake on respawn broadcast"
            );
            let started = hive_router::tokio::time::Instant::now();
            provider.generation.store(3, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);
            for rx in [&mut rx1, &mut rx2] {
                hive_router::tokio::time::timeout(Duration::from_secs(5), rx.changed())
                    .await
                    .expect("respawned monitor must deliver subsequent rotations")
                    .expect("watch channel must remain open");
            }
            assert!(
                started.elapsed() < AUTHORITY_GENERATION_POLL,
                "subsequent rotation must wake via push, elapsed={:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn shared_authority_monitor_clean_shutdown_handover_never_strands_subscriber() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
            watching: Arc<hive_router::tokio::sync::Notify>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                let watching = self.watching.clone();
                Some(Box::pin(async move {
                    watching.notify_one();
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("multi-thread tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let watching = Arc::new(hive_router::tokio::sync::Notify::new());
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
                watching: watching.clone(),
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );

            // Deterministic contention right at the `all_closed` shutdown
            // handover mutex boundary: hold the handover lock while dropping
            // the final receiver (parking the exiting monitor at the lock) and
            // launching a concurrent subscriber (also parked at the lock), then
            // release both simultaneously.
            let (rx1, first_monitor) = gateway.subscribe_authority_watch_with_handle();
            let first_monitor = first_monitor.expect("first subscriber must spawn monitor");
            hive_router::tokio::time::timeout(Duration::from_secs(10), watching.notified())
                .await
                .expect("first monitor should enter its select! wait");

            let (sub_tx, sub_rx) = hive_router::tokio::sync::oneshot::channel();
            {
                let _handover_lock = gateway
                    .authority_watch_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                drop(rx1);
                let gateway_clone = gateway.clone();
                let sub_started = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let sub_started_clone = sub_started.clone();
                hive_router::tokio::spawn(async move {
                    sub_started_clone.store(true, Ordering::Release);
                    let result = gateway_clone.subscribe_authority_watch_with_handle();
                    let _ = sub_tx.send(result);
                });
                let deadline = Instant::now() + Duration::from_secs(5);
                while !sub_started.load(Ordering::Acquire) {
                    assert!(
                        Instant::now() < deadline,
                        "concurrent subscriber task did not start"
                    );
                    std::thread::yield_now();
                }
                // Brief contention window so both tasks park on `_handover_lock`.
                std::thread::sleep(Duration::from_millis(15));
            }

            let (mut rx2, maybe_respawned) =
                hive_router::tokio::time::timeout(Duration::from_secs(10), sub_rx)
                    .await
                    .expect("concurrent subscriber must complete once handover lock drops")
                    .expect("subscriber task must not panic");

            assert!(
                gateway.authority_watch_started(),
                "monitor must remain active after concurrent shutdown handover"
            );
            let mut generation = 2_u64;
            provider.generation.store(generation, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);
            hive_router::tokio::time::timeout(Duration::from_secs(10), rx2.changed())
                .await
                .expect("subscriber must never be stranded after shutdown handover")
                .expect("watch channel must remain open");

            // Drop `rx2` so whichever monitor is running exits cleanly before
            // the repeated concurrent handover stress loop.
            drop(rx2);
            if let Some(respawned) = maybe_respawned {
                hive_router::tokio::time::timeout(Duration::from_secs(10), respawned)
                    .await
                    .expect("respawned monitor must exit cleanly")
                    .expect("respawned monitor must not panic");
            }
            hive_router::tokio::time::timeout(Duration::from_secs(10), first_monitor)
                .await
                .expect("initial monitor must exit cleanly")
                .expect("initial monitor must not panic");
            assert!(!gateway.authority_watch_started());

            // Repeated barrier-synchronized concurrent drop-last + subscribe
            // across worker threads must never strand a subscriber.
            let mut active_rx = gateway.subscribe_authority_watch();
            for _ in 0..100 {
                let barrier = Arc::new(std::sync::Barrier::new(2));
                let drop_barrier = barrier.clone();
                let prev_rx = active_rx;
                let dropper = hive_router::tokio::task::spawn_blocking(move || {
                    drop_barrier.wait();
                    drop(prev_rx);
                });
                let sub_barrier = barrier;
                let gateway_clone = gateway.clone();
                let handle = hive_router::tokio::runtime::Handle::current();
                let subscriber = hive_router::tokio::task::spawn_blocking(move || {
                    let _entered = handle.enter();
                    sub_barrier.wait();
                    gateway_clone.subscribe_authority_watch()
                });
                dropper.await.expect("dropper task must not panic");
                active_rx = subscriber.await.expect("subscriber task must not panic");

                assert!(
                    gateway.authority_watch_started(),
                    "live subscriber must always have a running monitor"
                );
                generation += 1;
                provider.generation.store(generation, Ordering::Release);
                provider.changes.send_modify(|n| *n += 1);
                hive_router::tokio::time::timeout(Duration::from_secs(10), active_rx.changed())
                    .await
                    .expect("surviving receiver must wake promptly on rotation after handover")
                    .expect("watch channel must remain open");
            }

            drop(active_rx);
            hive_router::tokio::time::timeout(Duration::from_secs(10), async {
                while gateway.authority_watch_started() {
                    hive_router::tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("monitor must shut down cleanly once final receiver drops");
        });
    }

    #[test]
    fn watched_connection_subscribe_catches_pre_subscribe_rotation_and_skips_unwatched() {
        #[derive(Debug)]
        struct PushAuthProvider {
            generation: std::sync::atomic::AtomicU64,
            changes: hive_router::tokio::sync::watch::Sender<u64>,
        }

        impl AuthenticationProvider for PushAuthProvider {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new(
                    "subject",
                    ["scope"],
                    SystemTime::now().checked_add(Duration::from_secs(60)),
                )
            }

            fn verification_generation(&self) -> Option<u64> {
                Some(self.generation.load(Ordering::Acquire))
            }

            fn wait_for_authority_change(&self) -> Option<futures::future::BoxFuture<'_, ()>> {
                let mut rx = self.changes.subscribe();
                Some(Box::pin(async move {
                    let _ = rx.changed().await;
                }))
            }
        }

        let runtime = hive_router::tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("paused tokio runtime should build");

        runtime.block_on(async {
            let (changes, _) = hive_router::tokio::sync::watch::channel(0_u64);
            let provider = Arc::new(PushAuthProvider {
                generation: std::sync::atomic::AtomicU64::new(1),
                changes,
            });
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default(),
                provider.clone(),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );

            let principal = provider.authenticate_bearer("token").unwrap();
            // An unwatched principal produces `None` and never spawns the monitor.
            assert!(ConnectionAuthority::from_principal("token", &principal, None).is_none());
            assert!(!gateway.authority_watch_started());

            // Simulate a rotation landing after authenticating at gen 1 and before
            // subscribing to the shared monitor.
            let authority = ConnectionAuthority::from_principal("token", &principal, Some(1))
                .expect("tracked verification generation produces ConnectionAuthority");
            provider.generation.store(2, Ordering::Release);
            provider.changes.send_modify(|n| *n += 1);

            let mut rx = gateway.subscribe_authority_watch_for(&authority);
            assert!(gateway.authority_watch_started());
            let started = hive_router::tokio::time::Instant::now();
            hive_router::tokio::time::timeout(Duration::from_secs(5), rx.changed())
                .await
                .expect(
                    "rotation between auth and subscribe must immediately mark receiver changed",
                )
                .expect("watch channel must remain open");
            assert_eq!(
                started.elapsed(),
                Duration::ZERO,
                "pre-subscribe rotation must mark receiver changed immediately"
            );
        });
    }

    #[test]
    fn indexed_operation_lookup_stays_synchronized_across_insert_remove_and_terminate() {
        let gateway = test_gateway();
        let state = operation_test_state(gateway.clone());
        {
            let mut borrowed = state.borrow_mut();
            assert_eq!(borrowed.public_id_for_internal("sub"), Some("sub"));
            assert!(borrowed.operation_by_internal_id_mut("sub").is_some());
            borrowed.insert_operation(
                "client-a".into(),
                Operation {
                    internal_id: "99".into(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            assert_eq!(borrowed.public_id_for_internal("99"), Some("client-a"));
            borrowed.remove_operation("client-a");
            assert_eq!(borrowed.public_id_for_internal("99"), None);
            assert!(borrowed.operation_by_internal_id_mut("99").is_none());
            borrowed.terminate();
            assert!(borrowed.operations.is_empty());
            assert!(borrowed.internal_to_public.is_empty());
        }
        assert_eq!(gateway.active_operations.load(Ordering::Acquire), 0);
    }

    #[test]
    fn bridge_queue_capacity_respects_lower_and_upper_bounds() {
        let make = |broadcast_capacity| {
            SubscriptionGateway::new(
                SubscriptionConfig::new().with_broadcast_capacity(broadcast_capacity),
                Arc::new(UnusedAuthentication),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:4000".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            )
            .bridge_queue_capacity()
        };
        assert_eq!(make(2), MIN_BRIDGE_QUEUE_CAPACITY);
        assert_eq!(make(32), 32);
        assert_eq!(make(256), 256);
        assert_eq!(make(1024), 1024);
        assert_eq!(make(100_000), MAX_BRIDGE_QUEUE_CAPACITY);
    }

    /// Configuration stops at 64 KiB today. The codec must follow whatever is
    /// configured, not Ntex's own 4 MiB message default.
    #[test]
    fn public_codec_takes_its_message_limit_from_the_configuration_alone() {
        use hive_router::ntex::{
            codec::{Decoder as _, Encoder as _},
            util::{BytePageSize, BytePages, BytesMut},
        };

        let limit = 5 * 1024 * 1024;
        let decode = |length: usize| {
            let mut pages = BytePages::new(BytePageSize::default());
            ntex_ws::Codec::new()
                .set_client_mode()
                .encode(ws::Message::Text("a".repeat(length).into()), &mut pages)
                .unwrap();
            let mut wire = BytesMut::with_capacity(pages.len());
            while let Some(page) = pages.take() {
                wire.extend_from_slice(&page.freeze());
            }
            public_codec(limit).decode(&mut wire)
        };
        assert!(matches!(decode(limit), Ok(Some(ws::Frame::Text(text))) if text.len() == limit));
        assert!(matches!(
            decode(limit + 1),
            Err(ntex_ws::error::ProtocolError::Overflow)
        ));
    }

    #[ntex::test]
    async fn pq_sized_16kb_connection_init_payload_passes_and_oversize_fails_closed() {
        use hive_router::ntex::{
            codec::{Decoder as _, Encoder as _},
            util::{BytePageSize, BytePages, BytesMut},
        };

        let config = SubscriptionConfig::default();
        assert!(
            config.max_client_message_bytes >= 16 * 1024,
            "default max_client_message_bytes ({}) must comfortably fit >= 16 KiB PQ connection_init payloads",
            config.max_client_message_bytes
        );

        let client_codec = ntex_ws::Codec::new().set_client_mode();
        let server_codec = public_codec(config.max_client_message_bytes);
        let encode_client_frame = |text: String| {
            let mut pages = BytePages::new(BytePageSize::default());
            client_codec
                .encode(ws::Message::Text(text.into()), &mut pages)
                .expect("client codec should encode test frame");
            let mut wire = BytesMut::with_capacity(pages.len());
            while let Some(page) = pages.take() {
                wire.extend_from_slice(&page.freeze());
            }
            wire
        };

        // Build a 16 KiB graphql-transport-ws `connection_init` frame carrying a
        // PQ-sized bearer token in `payload.authorization`, and verify it passes
        // through the real bounded WebSocket server codec and auth extractor.
        let token_len = 16 * 1024;
        let pq_token = "A".repeat(token_len);
        let init_frame = json!({
            "type": "connection_init",
            "payload": {
                "authorization": format!("Bearer {pq_token}"),
            }
        });
        let encoded = init_frame.to_string();
        assert!(encoded.len() > 16 * 1024);
        assert!(encoded.len() <= config.max_client_message_bytes);

        let mut wire = encode_client_frame(encoded);
        let decoded = server_codec
            .decode(&mut wire)
            .expect("server codec must accept 16 KiB PQ connection_init frame")
            .expect("complete frame should decode");
        let ws::Frame::Text(decoded_bytes) = decoded else {
            panic!("expected decoded text frame, got {decoded:?}");
        };
        let decoded_json: Value = serde_json::from_slice(&decoded_bytes)
            .expect("decoded connection_init payload should be valid JSON");
        let auth = connection_init_authorization(&decoded_json)
            .expect("16 KiB connection_init authorization must extract");
        assert_eq!(
            crate::server::strict_bearer_token(auth),
            Some(pq_token.as_str())
        );

        // Drive both real oversize frame guards with a `connection_init` payload
        // exceeding `max_client_message_bytes`:
        // 1) the bounded `ntex_ws::Codec` rejects it with `ProtocolError::Overflow`,
        // 2) `handle_frame` rejects it with close code 4400 ("Client message is too large").
        let oversize_token = "A".repeat(config.max_client_message_bytes + 1);
        let oversize_encoded = json!({
            "type": "connection_init",
            "payload": {
                "authorization": format!("Bearer {oversize_token}"),
            }
        })
        .to_string();
        assert!(oversize_encoded.len() > config.max_client_message_bytes);

        let mut oversize_wire = encode_client_frame(oversize_encoded.clone());
        assert!(
            matches!(
                server_codec.decode(&mut oversize_wire),
                Err(ntex_ws::error::ProtocolError::Overflow)
            ),
            "bounded WebSocket server codec must fail closed with ProtocolError::Overflow"
        );

        let gateway = test_gateway();
        let state = Rc::new(RefCell::new(ConnectionState {
            gateway,
            phase: ConnectionPhase::WaitingForInit,
            internal_sink: None,
            connection_continuity: None,
            internal_closed: None,
            subscribe_gate: Arc::new(hive_router::tokio::sync::Mutex::new(())),
            pending_early_reply: None,
            pending_subscribes: BTreeMap::new(),
            next_pending_subscribe: 0,
            operations: BTreeMap::new(),
            internal_to_public: HashMap::new(),
            next_operation: 0,
            permit: None,
            authority: None,
            public_sink: None,
            local_loss: hive_router::tokio::sync::watch::channel(0).0,
            queue_bytes: BridgeQueueBytes::default(),
            reserved_complete_bytes: 0,
            last_activity: Instant::now(),
            recovery: Recovery::default(),
            operation_ended: Rc::default(),
        }));
        let (client_io, _server_io) = hive_router::ntex::io::testing::IoTest::create();
        let io = hive_router::ntex::io::Io::new(client_io, SharedCfg::default());
        let sink = PublicWsSink::new(io.get_ref(), server_codec);

        let reply = handle_frame(
            ws::Frame::Text(oversize_encoded.into()),
            sink,
            state.clone(),
        )
        .await
        .expect("handle_frame should return a protocol close message rather than an IO error");
        let Some(ws::Message::Close(Some(reason))) = reply else {
            panic!("oversize connection_init frame must close the connection, got {reply:?}");
        };
        assert_eq!(reason.code, 4400_u16.into());
        assert_eq!(
            reason.description.as_deref(),
            Some("Client message is too large")
        );
        assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
    }

    #[ntex::test]
    async fn connection_result_buffer_budget_bounds_subscription_queue_and_reclaims_on_drop() {
        let state = operation_test_state(test_gateway());
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                "pub-a".to_owned(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                "pub-b".to_owned(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(32);
        let budget = state
            .borrow()
            .gateway
            .config
            .connection_result_buffer_bytes();
        let chunk_text = format!(
            r#"{{"type":"next","id":"1","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "a".repeat(64 * 1024)
        );
        let chunk_bytes = hive_router::ntex::util::Bytes::from(chunk_text);

        // 15 x 64 KiB frames (~960 KiB) fit comfortably inside the default 1 MiB + 64 KiB budget.
        for _ in 0..15 {
            let leftover = enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(chunk_bytes.clone())),
                None,
                &state,
            );
            assert!(leftover.is_none());
        }
        let queued = state.borrow().queue_bytes.get();
        assert!(queued >= 15 * 64 * 1024);
        assert!(queued <= budget);
        assert!(!state.borrow().operations["pub-a"].lost);
        assert!(!state.borrow().operations["pub-b"].lost);

        // Two more 64 KiB frames push past 1 MiB + 64 KiB: only pub-a is marked lost,
        // pub-b stays intact, and queued bytes never exceed the budget.
        let _ = enqueue_subscription_frame(
            &tx,
            InternalFrame::Frame(ws::Frame::Text(chunk_bytes.clone())),
            None,
            &state,
        );
        let _ = enqueue_subscription_frame(
            &tx,
            InternalFrame::Frame(ws::Frame::Text(chunk_bytes.clone())),
            None,
            &state,
        );
        assert!(
            state.borrow().queue_bytes.get() <= budget,
            "queued bytes must stay within the per-connection budget"
        );
        assert!(state.borrow().operations["pub-a"].lost);
        assert!(
            !state.borrow().operations["pub-b"].lost,
            "sibling subscription must not be marked lost by pub-a's overflow"
        );

        // Draining the receiver releases every QueuedBytesGuard back to zero.
        while rx.try_recv().is_ok() {}
        assert_eq!(state.borrow().queue_bytes.get(), 0);

        // pub-b can immediately enqueue again once the budget is reclaimed.
        let small_b = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"2","payload":{"data":{"v":"ok"}}}"#,
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(small_b)),
                None,
                &state,
            )
            .is_none()
        );
        assert!(!state.borrow().operations["pub-b"].lost);
        assert!(state.borrow().queue_bytes.get() > 0);
        while rx.try_recv().is_ok() {}
        assert_eq!(state.borrow().queue_bytes.get(), 0);
    }

    #[ntex::test]
    async fn stalled_public_socket_bounds_buffered_bytes_for_one_shots_and_subscriptions() {
        let state = operation_test_state(test_gateway());
        let budget = state
            .borrow()
            .gateway
            .config
            .connection_result_buffer_bytes();
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        // Zero remote buffer capacity simulates a client that never reads.
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());
        assert_eq!(sink.unsent_bytes(), 0);

        // One 256 KiB write fills part of the default 1 MiB + 64 KiB budget.
        let quarter_mib_frame = format!(
            r#"{{"id":"q0","type":"next","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "b".repeat(256 * 1024)
        );
        sink.send(ws::Message::Text(quarter_mib_frame.into()))
            .await
            .expect("initial write within budget should buffer");
        assert!(sink.unsent_bytes() >= 256 * 1024);
        assert!(sink.unsent_bytes() <= budget);

        // A one-shot refusal emits only the tiny RESPONSE_BUFFER_EXCEEDED error +
        // complete and never buffers the large payload.
        let unsent_before = sink.unsent_bytes();
        state.borrow_mut().insert_operation(
            "q1".to_owned(),
            Operation {
                internal_id: "1".to_owned(),
                epoch: 0,
                subscription: false,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        handle_one_shot_buffer_exceeded("1", &sink, &state).await;
        assert!(
            !state.borrow().operations.contains_key("q1"),
            "refused one-shot must be removed from active operations"
        );
        let growth = sink.unsent_bytes().saturating_sub(unsent_before);
        assert!(
            growth < 1024,
            "RESPONSE_BUFFER_EXCEEDED refusal must write only small control frames, grew by {growth}"
        );

        // Subscription queuing accounts for existing unsent bytes on the stalled socket.
        state.borrow_mut().insert_operation(
            "sub1".to_owned(),
            Operation {
                internal_id: "2".to_owned(),
                epoch: 0,
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        let (tx, _rx) = hive_router::tokio::sync::mpsc::channel(32);
        let huge_sub = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"type":"next","id":"2","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "c".repeat(1024 * 1024 - 1024)
        ));
        let _ = enqueue_subscription_frame(
            &tx,
            InternalFrame::Frame(ws::Frame::Text(huge_sub)),
            Some(&sink),
            &state,
        );
        assert!(
            state.borrow().operations["sub1"].lost,
            "combined unsent + queued bytes exceeding budget must mark the subscription lost"
        );
        assert_eq!(state.borrow().queue_bytes.get(), 0);
        assert!(sink.unsent_bytes() <= budget);

        // Filling the write buffer right up to the text budget causes
        // send_bounded_control_or_terminate to encode a Close(1008) frame in the
        // reserved headroom and close the stalled socket without exceeding the budget.
        let remaining = text_limit
            .saturating_sub(sink.unsent_bytes())
            .saturating_sub(128);
        sink.send(ws::Message::Text("d".repeat(remaining).into()))
            .await
            .expect("buffer up to hard budget");
        let before_close = sink.unsent_bytes();
        assert!(before_close <= text_limit);
        let sent = send_bounded_control_or_terminate(&sink, &state, "x".repeat(256)).await;
        assert!(
            !sent,
            "stalled socket at the hard budget must close instead of growing past it"
        );
        assert!(
            sink.unsent_bytes() > before_close,
            "stalled socket cutoff must encode a Close(1008) frame in the reserved headroom"
        );
        assert!(
            sink.unsent_bytes() <= budget,
            "unsent bytes including Close(1008) frame must never exceed the connection budget"
        );
        assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
    }

    #[ntex::test]
    async fn oversized_subscription_event_delivers_earlier_queued_events_before_refusal() {
        let state = operation_test_state(test_gateway());
        state.borrow_mut().insert_operation(
            "pub-sub".to_owned(),
            Operation {
                internal_id: "7".to_owned(),
                epoch: 0,
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        let first_event = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"7","payload":{"data":{"n":1}}}"#,
        );
        let second_event = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"7","payload":{"data":{"n":2}}}"#,
        );
        let trailing_event = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"7","payload":{"data":{"n":3}}}"#,
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(first_event)),
                None,
                &state,
            )
            .is_none()
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(second_event)),
                None,
                &state,
            )
            .is_none()
        );
        // Oversized event enters the queue behind the two valid events rather
        // than jumping ahead and dropping them.
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::OversizedText {
                    prefix: br#"{"type":"next","id":"7","payload":{"data":"huge"#.to_vec(),
                },
                None,
                &state,
            )
            .is_none()
        );
        // Any trailing event after the oversized event is dropped.
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(trailing_event)),
                None,
                &state,
            )
            .is_none()
        );

        let f1 = rx.try_recv().expect("first valid event must stay queued");
        let f2 = rx.try_recv().expect("second valid event must stay queued");
        let f3 = rx
            .try_recv()
            .expect("oversized refusal must follow earlier valid events");
        assert!(rx.try_recv().is_err(), "trailing event must be dropped");

        match f1 {
            BridgeFrame::Next {
                internal_id,
                payload,
                ..
            } => {
                let text = public_next_message(&internal_id, &payload, &state).unwrap();
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["id"], "pub-sub");
                assert_eq!(parsed["payload"]["data"]["n"], 1);
            }
            _ => panic!("expected first Next frame"),
        }
        match f2 {
            BridgeFrame::Next {
                internal_id,
                payload,
                ..
            } => {
                let text = public_next_message(&internal_id, &payload, &state).unwrap();
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["id"], "pub-sub");
                assert_eq!(parsed["payload"]["data"]["n"], 2);
            }
            _ => panic!("expected second Next frame"),
        }
        assert!(matches!(
            f3,
            BridgeFrame::OversizedResult { internal_id } if internal_id.as_deref() == Some("7")
        ));

        // Also cover the exact-bound path (InternalFrame::Frame whose payload
        // exceeds max_result_bytes without crossing the internal frame ceiling):
        // enqueue_subscription_frame must still return None (queued behind
        // earlier events rather than returned inline) and drop trailing frames.
        state.borrow_mut().insert_operation(
            "pub-sub-exact".to_owned(),
            Operation {
                internal_id: "8".to_owned(),
                epoch: 0,
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        let exact_first = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"8","payload":{"data":{"n":10}}}"#,
        );
        let exact_second = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"8","payload":{"data":{"n":20}}}"#,
        );
        let max_result = state.borrow().gateway.max_result_bytes();
        let exact_oversized = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"type":"next","id":"8","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "o".repeat(max_result + 1024)
        ));
        let exact_trailing = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"8","payload":{"data":{"n":30}}}"#,
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(exact_first)),
                None,
                &state,
            )
            .is_none()
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(exact_second)),
                None,
                &state,
            )
            .is_none()
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(exact_oversized)),
                None,
                &state,
            )
            .is_none(),
            "exact-bound oversized subscription frame must queue behind earlier events, not return inline"
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(exact_trailing)),
                None,
                &state,
            )
            .is_none()
        );
        let e1 = rx.try_recv().expect("first valid event must stay queued");
        let e2 = rx.try_recv().expect("second valid event must stay queued");
        let e3 = rx
            .try_recv()
            .expect("exact-bound oversized refusal must follow earlier valid events");
        assert!(rx.try_recv().is_err(), "trailing event must be dropped");
        assert!(matches!(e1, BridgeFrame::Next { internal_id, .. } if internal_id == "8"));
        assert!(matches!(e2, BridgeFrame::Next { internal_id, .. } if internal_id == "8"));
        assert!(matches!(
            e3,
            BridgeFrame::OversizedResult { internal_id } if internal_id.as_deref() == Some("8")
        ));
    }

    #[ntex::test]
    async fn one_shot_admitted_near_budget_never_closes_connection_on_trailing_complete() {
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        let public_id = format!("oneshot-{}", "i".repeat(128));
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                "sibling-sub".to_owned(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                public_id.clone(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }

        // Build a 64 KiB one-shot payload and pre-fill the write buffer so
        // `expected_next_len + 40` bytes remain before `text_limit`: enough to
        // pass an admission check that only counts `next` (`+31` above
        // `expected_next_len`), but NOT enough for `next` plus its trailing
        // `complete` frame (which includes the 136-byte client-chosen id).
        let payload = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(64 * 1024)
        ));
        let expected_next_len = public_next_message("2", &payload, &state)
            .expect("operation is active")
            .len();
        let prefill_len = text_limit
            .saturating_sub(expected_next_len)
            .saturating_sub(40);
        // Server WS frame header for > 64 KiB is 10 bytes.
        sink.send(ws::Message::Text(
            "f".repeat(prefill_len.saturating_sub(10)).into(),
        ))
        .await
        .expect("prefill write buffer");
        assert!(
            text_limit.saturating_sub(sink.unsent_bytes()) < expected_next_len + 64,
            "prefill should leave tight slack before text_limit"
        );

        forward_one_shot_next("2", payload, &sink, &state, text_limit).await;

        // If the one-shot was admitted (still registered as active), Hive's
        // trailing `complete` frame arrives immediately in the same batch,
        // releases the held reserve in `public_server_message`, and goes
        // through `send_bounded_control_or_terminate`.
        if let Some(complete) =
            super::public_server_message(json!({"id": "2", "type": "complete"}), &state)
        {
            let sent = send_bounded_control_or_terminate(&sink, &state, complete).await;
            assert!(
                sent,
                "an admitted one-shot must leave room for its trailing complete frame without closing the connection"
            );
        }
        assert_eq!(state.borrow().reserved_complete_bytes, 0);

        assert_ne!(
            state.borrow().phase,
            ConnectionPhase::Closed,
            "tight-budget one-shot must not trip Close(1008) on its own trailing complete"
        );
        assert!(
            state.borrow().operations.contains_key("sibling-sub"),
            "sibling subscription must survive a tight-budget one-shot"
        );
    }

    #[ntex::test]
    async fn interleaved_one_shots_near_budget_hold_complete_reserves_without_closing_1008() {
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        let id_a = format!("oneshot-a-{}", "a".repeat(200));
        let id_b = format!("oneshot-b-{}", "b".repeat(200));
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                "sibling-sub".to_owned(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                id_a.clone(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                id_b.clone(),
                Operation {
                    internal_id: "3".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }

        let payload_a = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(32 * 1024)
        ));
        let payload_b = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "q".repeat(32 * 1024)
        ));
        let next_a_len = public_next_message("2", &payload_a, &state)
            .expect("op A active")
            .len();
        let next_b_len = public_next_message("3", &payload_b, &state)
            .expect("op B active")
            .len();
        let (_, reserve_b) = one_shot_complete_reserve(&id_b);

        // Leave room for next(A) + next(B) + one complete reserve (+32 bytes),
        // but NOT both complete reserves. Without held reserves, B steals A's
        // reserve and interleaved complete(A), complete(B) closes with 1008.
        let target_slack = next_a_len + 10 + next_b_len + 16 + reserve_b + 32;
        let prefill_len = text_limit.saturating_sub(target_slack);
        sink.send(ws::Message::Text(
            "f".repeat(prefill_len.saturating_sub(10)).into(),
        ))
        .await
        .expect("prefill write buffer");

        // Interleaved engine frame order: next(A), next(B), complete(A), complete(B).
        forward_one_shot_next("2", payload_a, &sink, &state, text_limit).await;
        forward_one_shot_next("3", payload_b, &sink, &state, text_limit).await;

        for internal_id in ["2", "3"] {
            if let Some(text) =
                super::public_server_message(json!({"id": internal_id, "type": "complete"}), &state)
            {
                let sent = send_bounded_control_or_terminate(&sink, &state, text).await;
                assert!(
                    sent,
                    "interleaved complete for internal id {internal_id} must not close connection with 1008"
                );
            }
        }

        assert_ne!(
            state.borrow().phase,
            ConnectionPhase::Closed,
            "interleaved one-shots near budget must not close connection with 1008"
        );
        assert!(
            state.borrow().operations.contains_key("sibling-sub"),
            "sibling subscription must survive interleaved one-shots near budget"
        );
        assert_eq!(
            state.borrow().reserved_complete_bytes,
            0,
            "held complete reserves must be fully released once operations finish"
        );

        // Verify held reserves also release cleanly on error, cancel (remove),
        // and connection termination, and that queued sibling subscription
        // frames account for the client-visible JSON-escaped public id length.
        let cancel_id = format!("cancel-{}", "c".repeat(64));
        let error_id = format!("error-{}", "e".repeat(64));
        let long_sub_id = format!("sub-{}", "s".repeat(256));
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                cancel_id.clone(),
                Operation {
                    internal_id: "10".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                error_id.clone(),
                Operation {
                    internal_id: "11".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                long_sub_id.clone(),
                Operation {
                    internal_id: "12".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.hold_complete_reserve("10", 120);
            s.hold_complete_reserve("11", 140);
            assert_eq!(s.reserved_complete_bytes, 260);
            // Client cancel removes the operation and releases its reserve.
            s.remove_operation(&cancel_id);
            assert_eq!(s.reserved_complete_bytes, 140);
        }
        // Engine error releases the operation's reserve through public_server_message.
        let _ = super::public_server_message(
            json!({"id": "11", "type": "error", "payload": [{"message": "err"}]}),
            &state,
        );
        assert_eq!(state.borrow().reserved_complete_bytes, 0);

        // Queued sibling subscription frame counts client-visible public id length
        // (260+ bytes), not the 2-byte internal id "12".
        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        let tiny_event = hive_router::ntex::util::Bytes::from_static(
            br#"{"type":"next","id":"12","payload":{"data":{"ok":true}}}"#,
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(tiny_event)),
                None,
                &state,
            )
            .is_none()
        );
        assert!(
            state.borrow().queue_bytes.get() >= long_sub_id.len() + 48,
            "queued subscription frame must account for client-visible public id length"
        );
        let _ = rx.try_recv();
        assert_eq!(state.borrow().queue_bytes.get(), 0);

        // Connection termination releases any still-held reserve.
        {
            let mut s = state.borrow_mut();
            s.hold_complete_reserve("12", 200);
            assert_eq!(s.reserved_complete_bytes, 200);
            s.terminate();
            assert_eq!(s.reserved_complete_bytes, 0);
        }
    }

    #[test]
    fn internal_frame_ceiling_is_pinned_to_max_result_bytes_plus_64_kib() {
        use hive_router::ntex::codec::Decoder;
        use hive_router::ntex::util::BytesMut;

        let config = SubscriptionConfig::default().with_max_result_bytes(256 * 1024);
        assert_eq!(
            config.internal_frame_max_bytes(),
            256 * 1024 + 64 * 1024,
            "internal frame ceiling must stay pinned to max_result_bytes + 64 KiB"
        );

        let ceiling = config.internal_frame_max_bytes();
        let codec = InternalWsCodec::new(ceiling);

        // Exactly at the ceiling: decoded as a normal Frame.
        let mut at_ceiling = BytesMut::new();
        let at_payload = vec![b'a'; ceiling];
        at_ceiling.extend_from_slice(&[0x81, 127]);
        at_ceiling.extend_from_slice(&(at_payload.len() as u64).to_be_bytes());
        at_ceiling.extend_from_slice(&at_payload);
        let decoded = codec
            .decode(&mut at_ceiling)
            .expect("frame at ceiling must decode")
            .expect("frame at ceiling must complete");
        assert!(matches!(
            decoded,
            InternalFrame::Frame(ws::Frame::Text(ref bytes)) if bytes.len() == ceiling
        ));

        // 1 byte above the ceiling: drained on the fly as OversizedText.
        let mut over_ceiling = BytesMut::new();
        let mut over_payload = br#"{"type":"next","id":"9","payload":{"data":""#.to_vec();
        over_payload.resize(ceiling + 1, b'b');
        over_ceiling.extend_from_slice(&[0x81, 127]);
        over_ceiling.extend_from_slice(&(over_payload.len() as u64).to_be_bytes());
        over_ceiling.extend_from_slice(&over_payload);
        let drained = codec
            .decode(&mut over_ceiling)
            .expect("frame 1 byte over ceiling must drain without error")
            .expect("drained frame must complete");
        assert!(matches!(drained, InternalFrame::OversizedText { .. }));
    }

    #[ntex::test]
    async fn queued_subscription_terminal_frames_charge_public_id_len() {
        let state = operation_test_state(test_gateway());
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        // Charge and release for queued subscription `error` and `complete`
        // frames with long JSON-escaped client IDs must use the public ID
        // length (including JSON escaping and frame-header margin), not the
        // short internal ID length.
        let sub_err_id = format!("sub-err-\"\\\u{0001}🦀-{}", "e".repeat(4_000));
        let sub_done_id = format!("sub-done-\"\\\u{0001}🦀-{}", "d".repeat(4_000));
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                sub_err_id.clone(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                sub_done_id.clone(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        let raw_err = hive_router::ntex::util::Bytes::from_static(
            br#"{"id":"1","type":"error","payload":[{"message":"boom"}]}"#,
        );
        let raw_done =
            hive_router::ntex::util::Bytes::from_static(br#"{"id":"2","type":"complete"}"#);
        let expected_err_text =
            json!({"id": sub_err_id, "type": "error", "payload": [{"message": "boom"}]})
                .to_string();
        let expected_done_text = json!({"id": sub_done_id, "type": "complete"}).to_string();
        let expected_err_charge = expected_err_text.len() + 16;
        let expected_done_charge = expected_done_text.len() + 16;

        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw_err)),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_err_charge,
            "queued subscription error frame must be charged with JSON-escaped public id length"
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw_done)),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_err_charge + expected_done_charge,
            "queued subscription complete frame must be charged with JSON-escaped public id length"
        );
        drop(rx.try_recv().expect("queued error frame"));
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_done_charge,
            "releasing queued error frame must match its exact charge"
        );
        drop(rx.try_recv().expect("queued complete frame"));
        assert_eq!(
            state.borrow().queue_bytes.get(),
            0,
            "releasing queued complete frame must match its exact charge"
        );
    }

    #[ntex::test]
    async fn interleaved_queued_subscription_error_and_one_shot_never_closes_1008() {
        // Interleaved scenario (#1603): a subscription with a long client ID
        // queues a terminal `error` frame while a one-shot near the budget runs
        // with its `next` and `complete` separated, and `forward_queued_message`
        // drains the queued subscription frame between `next(A)` and `complete(A)`.
        // Without public-ID charging and reserve-aware final checks, A is
        // admitted against the undercounted queue, the drained `error` frame
        // consumes A's reserve, and `complete(A)` closes the connection with 1008.
        let oneshot_id = format!("oneshot-a-{}", "a".repeat(250));
        let long_sub_id = format!("sub-long-\"\\-{}", "s".repeat(500));
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub_id.clone(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                "sibling-sub".to_owned(),
                Operation {
                    internal_id: "3".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }

        let payload_a = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(32 * 1024)
        ));
        let next_a_len = public_next_message("2", &payload_a, &state)
            .expect("one-shot A active")
            .len();
        let public_err_len =
            json!({"id": long_sub_id, "type": "error", "payload": [{"message": "boom"}]})
                .to_string()
                .len();

        // Leave room for next(A) + the public error frame (+24 bytes), which is
        // less than next(A) + public error frame + complete_reserve(A), but
        // enough to admit next(A) if the queued error frame was only charged
        // with its 2-byte internal ID.
        let target_slack = next_a_len + 10 + public_err_len + 24;
        let prefill_len = text_limit.saturating_sub(target_slack);
        sink.send(ws::Message::Text(
            "f".repeat(prefill_len.saturating_sub(10)).into(),
        ))
        .await
        .expect("prefill write buffer");

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        let queued_err = hive_router::ntex::util::Bytes::from_static(
            br#"{"id":"1","type":"error","payload":[{"message":"boom"}]}"#,
        );
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(queued_err)),
                Some(&sink),
                &state,
            )
            .is_none()
        );

        // One-shot A's `next` arrives while the subscription error is queued.
        forward_one_shot_next("2", payload_a, &sink, &state, text_limit).await;

        // Forward loop drains the queued subscription error BEFORE `complete(A)`.
        match rx.try_recv().expect("queued subscription error frame") {
            BridgeFrame::Message {
                message,
                raw_bytes,
                _queued,
            } => {
                assert!(
                    forward_queued_message(message, raw_bytes, _queued, &sink, &state, text_limit)
                        .await,
                    "draining queued subscription error must not close connection"
                );
            }
            _ => panic!("expected queued BridgeFrame::Message"),
        }
        assert!(
            state.borrow().public_id_for_internal("1").is_none(),
            "forward_queued_message should end the subscription"
        );

        // Now Hive's separated `complete(A)` arrives.
        if let Some(complete_text) =
            super::public_server_message(json!({"id": "2", "type": "complete"}), &state)
        {
            let sent = send_bounded_control_or_terminate(&sink, &state, complete_text).await;
            assert!(
                sent,
                "separated complete(A) must not close connection with 1008"
            );
        }

        assert_ne!(
            state.borrow().phase,
            ConnectionPhase::Closed,
            "interleaved queued subscription error and one-shot must not close with 1008"
        );
        assert!(
            state.borrow().operations.contains_key("sibling-sub"),
            "sibling subscription must survive"
        );
        assert_eq!(state.borrow().queue_bytes.get(), 0);
        assert_eq!(state.borrow().reserved_complete_bytes, 0);
    }

    #[ntex::test]
    async fn queued_subscription_message_final_check_respects_held_complete_reserves() {
        // Direct guard on the final pre-send check of `BridgeFrame::Message`
        // in `forward_queued_message`: pre-mark the subscription lost so
        // `public_server_message` produces `continuity_error(&long_sub_id)` and
        // leave room for that text frame alone (`continuity_len + 24`) but NOT
        // for `continuity_len + 16 + reserve_a`. If the final check omits
        // `reserved_complete_bytes`, `forward_queued_message` writes the
        // `continuity_error` into A's reserve (returning `true` with
        // `unsent_delta >= continuity_len`) and A's subsequent `complete` trips
        // Close(1008). With the reserve term present, it refuses to write the
        // text frame into the reserve and encodes only the small Close(1008)
        // frame inside `CLOSE_FRAME_HEADROOM`.
        let oneshot_id = format!("oneshot-a-{}", "a".repeat(250));
        let long_sub_id = format!("sub-long-\"\\-{}", "s".repeat(500));
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let budget = state
            .borrow()
            .gateway
            .config
            .connection_result_buffer_bytes();
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        let (_, reserve_a) = one_shot_complete_reserve(&oneshot_id);
        let continuity_len = continuity_error(&long_sub_id).to_string().len();
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub_id.clone(),
                Operation {
                    internal_id: "1".to_owned(),
                    epoch: 0,
                    subscription: true,
                    lost: true,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "2".to_owned(),
                    epoch: 0,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.hold_complete_reserve("2", reserve_a);
        }
        // Leave enough room for `continuity_error(&long_sub_id)` alone (+24
        // bytes), but NOT enough when `reserve_a` is also accounted for.
        let slack = continuity_len + 24;
        assert!(slack >= continuity_len + 16);
        assert!(slack < continuity_len + 16 + reserve_a);
        let prefill = text_limit.saturating_sub(slack);
        sink.send(ws::Message::Text(
            "f".repeat(prefill.saturating_sub(10)).into(),
        ))
        .await
        .expect("prefill write buffer");
        let unsent_before = sink.unsent_bytes();

        let raw_complete =
            hive_router::ntex::util::Bytes::from_static(br#"{"id":"1","type":"complete"}"#);
        let parsed = BridgeFrame::parse(InternalFrame::Frame(ws::Frame::Text(raw_complete)), 65536)
            .expect("valid complete frame");
        let sent = match parsed {
            BridgeFrame::Message {
                message,
                raw_bytes,
                _queued,
            } => {
                forward_queued_message(message, raw_bytes, _queued, &sink, &state, text_limit).await
            }
            _ => panic!("expected BridgeFrame::Message"),
        };
        let unsent_delta = sink.unsent_bytes().saturating_sub(unsent_before);
        assert!(
            !sent,
            "queued message that only fits by consuming a held reserve must not be sent"
        );
        assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
        assert!(
            unsent_delta < continuity_len,
            "must write only Close(1008), not the {continuity_len}-byte continuity_error text frame (delta={unsent_delta})"
        );
        assert!(
            sink.unsent_bytes() <= budget,
            "unsent bytes including Close(1008) must stay within the connection budget"
        );
    }

    #[ntex::test]
    async fn interleaved_budget_orderings_preserve_admitted_one_shot_complete_reserves() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Ev {
            E1,
            E2,
            E3,
            A,
            B,
            Ca,
            Cb,
            D,
        }

        async fn run_ordering(order: &[Ev], free: usize, label: &str) {
            let gateway = SubscriptionGateway::new(
                SubscriptionConfig::default().with_max_result_bytes(4096),
                Arc::new(UnusedAuthentication),
                InternalSubscriptionEndpoint::generate().unwrap(),
                "127.0.0.1:12345".parse().unwrap(),
                Arc::new(RouterMetrics::default()),
                None,
                false,
                DocumentLimits::default(),
                None,
                crate::drain::Drain::default(),
            );
            let state = operation_test_state(gateway);
            let limit = state.borrow().gateway.connection_result_text_limit_bytes();
            let epoch = state.borrow().gateway.internal.continuity.epoch();
            let l1 = format!("e1-\"\\\u{1}-{}", "x".repeat(600));
            let l2 = format!("e2-\"\\\u{1}🦀-{}", "y".repeat(800));
            let l3 = format!("e3-\"-{}", "z".repeat(300));
            let a = format!("oneshot-a-\"-{}", "a".repeat(250));
            let b = format!("oneshot-b-{}", "b".repeat(120));
            let op = |internal: &str, subscription: bool| Operation {
                internal_id: internal.to_owned(),
                epoch,
                subscription,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            };
            {
                let mut s = state.borrow_mut();
                s.insert_operation(l1, op("i1", true));
                s.insert_operation(l2, op("i2", true));
                s.insert_operation(l3, op("i3", true));
                s.insert_operation(a.clone(), op("iA", false));
                s.insert_operation(b.clone(), op("iB", false));
            }
            let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
            server.remote_buffer_cap(0);
            let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
            let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());
            let target = limit.saturating_sub(free);
            let header = if target < 128 {
                2
            } else if target < 65_536 + 4 {
                4
            } else {
                10
            };
            if target > header {
                sink.send(ws::Message::Text("f".repeat(target - header).into()))
                    .await
                    .unwrap();
            }

            let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
            let mut a_admitted = false;
            let mut b_admitted = false;
            for (step, ev) in order.iter().copied().enumerate() {
                match ev {
                    Ev::E1 | Ev::E2 | Ev::E3 => {
                        let raw: &'static [u8] = match ev {
                            Ev::E1 => br#"{"id":"i1","type":"error","payload":[{"message":"boom"}]}"#,
                            Ev::E2 => br#"{"id":"i2","type":"complete"}"#,
                            _ => br#"{"id":"i3","type":"next","payload":{"data":{"v":"qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq"}}}"#,
                        };
                        assert!(
                            enqueue_subscription_frame(
                                &tx,
                                InternalFrame::Frame(ws::Frame::Text(
                                    hive_router::ntex::util::Bytes::from_static(raw),
                                )),
                                Some(&sink),
                                &state,
                            )
                            .is_none()
                        );
                    }
                    Ev::A | Ev::B => {
                        let (internal, public, fill) = if ev == Ev::A {
                            ("iA", &a, 800)
                        } else {
                            ("iB", &b, 400)
                        };
                        let payload = hive_router::ntex::util::Bytes::from(format!(
                            r#"{{"data":{{"v":"{}"}}}}"#,
                            "p".repeat(fill)
                        ));
                        forward_one_shot_next(internal, payload, &sink, &state, limit).await;
                        let admitted = state
                            .borrow()
                            .operations
                            .get(public)
                            .is_some_and(|op| op.complete_reserve_bytes > 0);
                        if ev == Ev::A {
                            a_admitted = admitted;
                        } else {
                            b_admitted = admitted;
                        }
                    }
                    Ev::Ca | Ev::Cb => {
                        let (internal, admitted) = if ev == Ev::Ca {
                            ("iA", a_admitted)
                        } else {
                            ("iB", b_admitted)
                        };
                        if let Some(text) = super::public_server_message(
                            json!({"id": internal, "type": "complete"}),
                            &state,
                        ) {
                            let sent = send_bounded_control_or_terminate(&sink, &state, text).await;
                            assert!(
                                sent || !admitted,
                                "{label}: admitted one-shot {internal}'s complete closed with 1008 at step {step}"
                            );
                        }
                    }
                    Ev::D => match rx.try_recv() {
                        Ok(BridgeFrame::Next {
                            internal_id,
                            payload,
                            _queued,
                        }) => {
                            drop(_queued);
                            let (queued_bytes, reserved, json_id_len) = {
                                let state = state.borrow();
                                let id_len =
                                    state.public_id_for_internal(&internal_id).map_or_else(
                                        || json_string_encoded_len(&internal_id),
                                        json_string_encoded_len,
                                    );
                                (
                                    state.queue_bytes.get(),
                                    state.reserved_complete_bytes,
                                    id_len,
                                )
                            };
                            let frame_bytes =
                                payload.len().saturating_add(json_id_len).saturating_add(48);
                            if sink
                                .unsent_bytes()
                                .saturating_add(queued_bytes)
                                .saturating_add(reserved)
                                .saturating_add(frame_bytes)
                                > limit
                            {
                                state.borrow_mut().lose_connection_subscriptions();
                            }
                            if let Some(text) = public_next_message(&internal_id, &payload, &state)
                            {
                                if sink
                                    .unsent_bytes()
                                    .saturating_add(state.borrow().reserved_complete_bytes)
                                    .saturating_add(text.len())
                                    .saturating_add(16)
                                    > limit
                                {
                                    close_stalled_connection(&sink, &state).await;
                                } else {
                                    let _ = sink.send(ws::Message::Text(text.into())).await;
                                }
                            }
                        }
                        Ok(BridgeFrame::Message {
                            message,
                            raw_bytes,
                            _queued,
                        }) => {
                            let _ = forward_queued_message(
                                message, raw_bytes, _queued, &sink, &state, limit,
                            )
                            .await;
                        }
                        _ => {}
                    },
                }
                if state.borrow().phase == ConnectionPhase::Closed {
                    break;
                }
                assert!(
                    sink.unsent_bytes()
                        .saturating_add(state.borrow().reserved_complete_bytes)
                        <= limit,
                    "{label}: unsent + reserved exceeded limit at step {step} ({ev:?})"
                );
            }
            drop(rx);
            assert_eq!(state.borrow().queue_bytes.get(), 0, "{label}: queue leak");
        }

        use Ev::*;
        // Fails when ONLY the `reserved_complete_bytes` term in
        // `forward_queued_message`'s final check is reverted: A's refusal
        // writes into queued space, draining E1 triggers continuity_error(l1),
        // which without the reserve term consumes B's reserve so Cb closes 1008.
        run_ordering(
            &[E1, B, E2, A, Ca, D, Cb, D],
            2132,
            "final-check reserve guard",
        )
        .await;
        // Fails when queued terminal frames undercharge public ID length.
        run_ordering(
            &[E1, E2, A, E3, D, Ca, D, D],
            1804,
            "single one-shot public-id charge",
        )
        .await;
        run_ordering(
            &[E1, E2, B, D, Cb, A, Ca, D],
            1271,
            "two one-shots public-id charge",
        )
        .await;
    }

    #[ntex::test]
    async fn continuity_watch_respects_held_one_shot_complete_reserves() {
        // 1. Tight-reserve case: when a lost subscription's continuity_error
        //    cannot fit without consuming an admitted one-shot's held complete
        //    reserve, the continuity watch must NOT write that continuity_error
        //    into the reserve; it closes the stalled connection inside
        //    CLOSE_FRAME_HEADROOM instead.
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let budget = state
            .borrow()
            .gateway
            .config
            .connection_result_buffer_bytes();
        let epoch = state.borrow().gateway.internal.continuity.epoch();
        let long_sub = format!("sub-long-{}", "s".repeat(4_000));
        let oneshot_id = format!("oneshot-a-{}", "a".repeat(250));
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub.clone(),
                Operation {
                    internal_id: "L".to_owned(),
                    epoch,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "A".to_owned(),
                    epoch,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());
        let (_gen_tx, gen_rx) = hive_router::tokio::sync::watch::channel(0_u64);
        spawn_continuity_watch(Rc::downgrade(&state), sink.clone(), gen_rx);
        hive_router::tokio::task::yield_now().await;

        let payload = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(2_000)
        ));
        let (json_id_len, reserve_a) = one_shot_complete_reserve(&oneshot_id);
        let need_a = payload.len() + json_id_len + 48 + reserve_a;
        let continuity_len = continuity_error(&long_sub).to_string().len();
        let next_a_wire_len = public_next_message("A", &payload, &state)
            .expect("A active")
            .len()
            + 4;
        // Leave `continuity_len + 24` bytes free AFTER `next(A)` is written:
        // enough for `continuity_error(&long_sub)` alone (`continuity_len + 16`),
        // but NOT enough alongside `reserve_a` (`continuity_len + 16 + reserve_a`).
        let slack_after_next = continuity_len + 24;
        assert!(slack_after_next >= continuity_len + 16);
        assert!(slack_after_next < continuity_len + 16 + reserve_a);
        let target = text_limit.saturating_sub(next_a_wire_len + slack_after_next);
        sink.send(ws::Message::Text(
            "f".repeat(target.saturating_sub(10)).into(),
        ))
        .await
        .unwrap();
        forward_one_shot_next("A", payload, &sink, &state, text_limit).await;
        assert_eq!(
            state.borrow().operations[&oneshot_id].complete_reserve_bytes,
            reserve_a
        );
        let unsent_after_next = sink.unsent_bytes();
        let actual_free = text_limit.saturating_sub(unsent_after_next);
        assert!(actual_free >= continuity_len + 16);
        assert!(actual_free < continuity_len + 16 + reserve_a);

        // Subscription event exceeds remaining budget -> marks L lost and wakes
        // the continuity watch.
        let raw = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"id":"L","type":"next","payload":{{"data":{{"v":"{}"}}}}}}"#,
            "q".repeat(4_500)
        ));
        let (tx, _rx) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw)),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert!(state.borrow().operations[&long_sub].lost);

        // Wait deterministically for the continuity watch to process the loss.
        for _ in 0..64 {
            if !state.borrow().operations.contains_key(&long_sub)
                || state.borrow().phase == ConnectionPhase::Closed
            {
                break;
            }
            hive_router::tokio::task::yield_now().await;
        }
        assert!(
            !state.borrow().operations.contains_key(&long_sub),
            "continuity watch must process the lost subscription"
        );
        let unsent_delta = sink.unsent_bytes().saturating_sub(unsent_after_next);
        assert_eq!(
            state.borrow().phase,
            ConnectionPhase::Closed,
            "unfit continuity_error must close the stalled connection instead of consuming A's reserve"
        );
        assert!(
            unsent_delta < continuity_len,
            "continuity watch must not write the {continuity_len}-byte error into A's reserve (delta={unsent_delta})"
        );
        assert!(
            sink.unsent_bytes() <= budget,
            "unsent bytes must never exceed the connection budget (unsent={}, budget={budget})",
            sink.unsent_bytes()
        );

        // 2. Ample-room case: when continuity_error fits alongside A's reserve,
        //    both continuity_error and A's separated complete succeed without 1008.
        let state2 = operation_test_state(test_gateway());
        let epoch2 = state2.borrow().gateway.internal.continuity.epoch();
        {
            let mut s = state2.borrow_mut();
            s.insert_operation(
                long_sub.clone(),
                Operation {
                    internal_id: "L".to_owned(),
                    epoch: epoch2,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "A".to_owned(),
                    epoch: epoch2,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        let (_client2, server2) = hive_router::ntex::io::testing::IoTest::create();
        server2.remote_buffer_cap(0);
        let server_io2 = hive_router::ntex::io::Io::new(server2, SharedCfg::default());
        let sink2 = PublicWsSink::new(server_io2.get_ref(), ntex_ws::Codec::new());
        let (_gen_tx2, gen_rx2) = hive_router::tokio::sync::watch::channel(0_u64);
        spawn_continuity_watch(Rc::downgrade(&state2), sink2.clone(), gen_rx2);
        hive_router::tokio::task::yield_now().await;

        let payload2 = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(2_000)
        ));
        let target2 = text_limit.saturating_sub(need_a + continuity_len + 128);
        sink2
            .send(ws::Message::Text(
                "f".repeat(target2.saturating_sub(10)).into(),
            ))
            .await
            .unwrap();
        forward_one_shot_next("A", payload2, &sink2, &state2, text_limit).await;
        {
            let mut s = state2.borrow_mut();
            s.operations.get_mut(&long_sub).unwrap().lost = true;
            s.local_loss
                .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
        }
        for _ in 0..64 {
            if !state2.borrow().operations.contains_key(&long_sub) {
                break;
            }
            hive_router::tokio::task::yield_now().await;
        }
        assert_ne!(state2.borrow().phase, ConnectionPhase::Closed);
        assert!(
            sink2
                .unsent_bytes()
                .saturating_add(state2.borrow().reserved_complete_bytes)
                <= text_limit
        );
        let complete_text =
            super::public_server_message(json!({"id": "A", "type": "complete"}), &state2)
                .expect("A still active");
        assert!(
            send_bounded_control_or_terminate(&sink2, &state2, complete_text).await,
            "separated complete(A) must succeed when continuity_error fit within budget"
        );
        assert_ne!(state2.borrow().phase, ConnectionPhase::Closed);
        assert_eq!(state2.borrow().reserved_complete_bytes, 0);
    }

    #[ntex::test]
    async fn continuity_watch_burst_stays_within_connection_result_budget() {
        let state = operation_test_state(test_gateway());
        let text_limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let budget = state
            .borrow()
            .gateway
            .config
            .connection_result_buffer_bytes();
        let epoch = state.borrow().gateway.internal.continuity.epoch();
        {
            let mut s = state.borrow_mut();
            for i in 0..28 {
                s.insert_operation(
                    format!("sub-{i}-{}", "s".repeat(60_000)),
                    Operation {
                        internal_id: format!("L{i}"),
                        epoch,
                        subscription: true,
                        lost: false,
                        oversized_queued: false,
                        complete_reserve_bytes: 0,
                        continuity: None,
                        life: None,
                    },
                );
            }
        }
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());
        let (_gen_tx, gen_rx) = hive_router::tokio::sync::watch::channel(0_u64);
        spawn_continuity_watch(Rc::downgrade(&state), sink.clone(), gen_rx);
        hive_router::tokio::task::yield_now().await;

        let target = text_limit.saturating_sub(100);
        sink.send(ws::Message::Text(
            "f".repeat(target.saturating_sub(10)).into(),
        ))
        .await
        .unwrap();
        state.borrow_mut().lose_connection_subscriptions();
        for _ in 0..64 {
            if state.borrow().phase == ConnectionPhase::Closed
                || state.borrow().operations.is_empty()
            {
                break;
            }
            hive_router::tokio::task::yield_now().await;
        }
        assert_eq!(
            state.borrow().phase,
            ConnectionPhase::Closed,
            "continuity watch burst that cannot fit must close the stalled connection"
        );
        assert!(
            sink.unsent_bytes() <= budget,
            "continuity watch burst must never exceed the per-connection budget (unsent={}, budget={budget})",
            sink.unsent_bytes()
        );
    }

    #[ntex::test]
    async fn queued_subscription_refusal_outcome_error_charges_marked_size() {
        let gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_max_result_bytes(64 * 1024),
            Arc::new(UnusedAuthentication),
            InternalSubscriptionEndpoint::generate().unwrap(),
            "127.0.0.1:12345".parse().unwrap(),
            Arc::new(RouterMetrics::default()),
            None,
            true,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = operation_test_state(gateway);
        let limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let epoch = state.borrow().gateway.internal.continuity.epoch();
        let long_sub = format!("sub-long-{}", "s".repeat(300));
        let oneshot_id = "oneshot-a".to_owned();
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub.clone(),
                Operation {
                    internal_id: "L".to_owned(),
                    epoch,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "A".to_owned(),
                    epoch,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        let errors = (0..40)
            .map(|i| {
                json!({
                    "message": format!("Unknown field f{i}"),
                    "extensions": {"code": "GRAPHQL_VALIDATION_FAILED"}
                })
            })
            .collect::<Vec<_>>();
        let raw = json!({"id": "L", "type": "error", "payload": errors}).to_string();
        let mut expected_public = json!({"id": long_sub, "type": "error", "payload": errors});
        crate::outcome::mark_hive_websocket_refusal(&mut expected_public);
        let expected_marked_charge = expected_public.to_string().len() + 16;

        let payload = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(2_000)
        ));
        let (json_id_len, reserve_a) = one_shot_complete_reserve(&oneshot_id);
        let need_a = payload.len() + json_id_len + 48 + reserve_a;
        let unmarked_charge = raw.len() - 3 + json_string_encoded_len(&long_sub) + 16;
        assert!(expected_marked_charge > unmarked_charge + 500);

        // Leave room for the unmarked charge + A, but NOT the marked charge + A.
        // Without charging the marked size, A is admitted against the undercounted
        // queue and draining the marked 40-error frame then closes with 1008.
        let target = limit.saturating_sub(unmarked_charge + need_a + 2);
        sink.send(ws::Message::Text(
            "f".repeat(target.saturating_sub(10)).into(),
        ))
        .await
        .unwrap();

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw.into())),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_marked_charge,
            "queued Hive refusal error with refusal_outcome enabled must charge the final marked size"
        );

        forward_one_shot_next("A", payload, &sink, &state, limit).await;
        assert!(
            !state.borrow().operations.contains_key(&oneshot_id),
            "one-shot A must be refused with RESPONSE_BUFFER_EXCEEDED rather than admitted against an undercounted queue"
        );

        let Ok(BridgeFrame::Message {
            message,
            raw_bytes,
            _queued,
        }) = rx.try_recv()
        else {
            panic!("expected queued BridgeFrame::Message");
        };
        assert!(
            forward_queued_message(message, raw_bytes, _queued, &sink, &state, limit).await,
            "draining the marked 40-error frame must succeed without closing 1008"
        );
        assert_ne!(state.borrow().phase, ConnectionPhase::Closed);
        assert_eq!(state.borrow().queue_bytes.get(), 0);
        assert_eq!(state.borrow().reserved_complete_bytes, 0);
    }

    #[test]
    fn ordinary_small_next_events_skip_document_refusal_restore() {
        use crate::document_limits::DocumentRefusal;

        // Every DocumentRefusal code is covered by the byte pre-filter, and
        // every code in `CODES` is returned by at least one `DocumentRefusal`.
        for code in DocumentRefusal::CODES {
            assert!(
                DocumentRefusal::ALL
                    .iter()
                    .any(|refusal| refusal.code() == code),
                "DocumentRefusal::CODES contains unused code {code:?}"
            );
        }
        for refusal in DocumentRefusal::ALL {
            assert!(
                DocumentRefusal::CODES.contains(&refusal.code()),
                "DocumentRefusal::CODES must include {:?}",
                refusal.code()
            );
            let payload = json!({
                "errors": [{
                    "message": refusal.message(),
                    "extensions": {"code": refusal.code()}
                }]
            })
            .to_string();
            assert!(
                may_be_document_refusal_payload(payload.as_bytes()),
                "pre-filter must admit {refusal:?}"
            );
        }

        // Ordinary small events and non-refusal small errors are rejected by
        // the byte pre-filter without parsing JSON and stay raw `next` frames.
        let ordinary_event = br#"{"data": {"tick": 1, "label": "ok"}}"#;
        let ordinary_error =
            br#"{"data": null, "errors": [{"message": "not found", "extensions": {"code": "NOT_FOUND"}}]}"#;
        let oversized_refusal = format!(
            r#"{{"errors":[{{"message":"{}","extensions":{{"code":"OPERATION_LIMIT_EXCEEDED","pad":"{}"}}}}]}}"#,
            DocumentRefusal::Fields.message(),
            "x".repeat(DOCUMENT_REFUSAL_PAYLOAD_MAX_BYTES)
        );
        assert!(!may_be_document_refusal_payload(ordinary_event));
        assert!(!may_be_document_refusal_payload(ordinary_error));
        assert!(!may_be_document_refusal_payload(
            oversized_refusal.as_bytes()
        ));

        for (op_id, raw) in [
            ("sub", ordinary_event.as_slice()),
            ("query", ordinary_event.as_slice()),
            ("sub", ordinary_error.as_slice()),
        ] {
            let state = operation_test_state(test_gateway());
            let text = public_next_message(op_id, raw, &state)
                .expect("ordinary small event must translate as raw next frame");
            let raw_str = std::str::from_utf8(raw).unwrap();
            assert_eq!(
                text,
                format!(r#"{{"id":"{op_id}","type":"next","payload":{raw_str}}}"#),
                "ordinary small event must keep its raw payload verbatim and not be restored"
            );
            assert!(
                state.borrow().public_id_for_internal(op_id).is_some(),
                "ordinary small event must leave operation {op_id} active"
            );
        }
    }

    fn decode_wire_frames(sink: &PublicWsSink) -> Vec<ws::Frame> {
        let mut bytes = sink.io().with_write_dst(|buf| {
            let mut out = hive_router::ntex::util::BytesMut::with_capacity(buf.len());
            for slice in buf.iter() {
                out.extend_from_slice(slice);
            }
            out
        });
        let codec = ntex_ws::Codec::new().set_client_mode().max_size(usize::MAX);
        let mut frames = Vec::new();
        while let Some(frame) = hive_router::ntex::codec::Decoder::decode(&codec, &mut bytes)
            .expect("valid server websocket frame")
        {
            frames.push(frame);
        }
        assert!(
            bytes.is_empty(),
            "unexpected trailing undecoded bytes: {}",
            bytes.len()
        );
        frames
    }

    async fn prefill_sink_to_exact_unsent(sink: &PublicWsSink, target_unsent: usize) {
        let header_len = if target_unsent.saturating_sub(4) < 65_536 {
            4
        } else {
            10
        };
        sink.send(ws::Message::Text(
            "f".repeat(target_unsent - header_len).into(),
        ))
        .await
        .unwrap();
        assert_eq!(sink.unsent_bytes(), target_unsent);
    }

    #[ntex::test]
    async fn queued_subscription_refusal_outcome_next_document_refusal_charges_marked_size() {
        let gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_max_result_bytes(64 * 1024),
            Arc::new(UnusedAuthentication),
            InternalSubscriptionEndpoint::generate().unwrap(),
            "127.0.0.1:12345".parse().unwrap(),
            Arc::new(RouterMetrics::default()),
            None,
            true,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = operation_test_state(gateway);
        let limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let epoch = state.borrow().gateway.internal.continuity.epoch();
        let long_sub = format!("sub-long-{}", "s".repeat(300));
        let oneshot_id = "oneshot-a".to_owned();
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub.clone(),
                Operation {
                    internal_id: "L".to_owned(),
                    epoch,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "A".to_owned(),
                    epoch,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        let refusal = crate::document_limits::DocumentRefusal::Fields;
        let refusal_payload = json!({
            "errors": [{
                "message": refusal.message(),
                "extensions": {"code": refusal.code()}
            }]
        })
        .to_string();
        let raw = format!(r#"{{"id":"L","type":"next","payload":{refusal_payload}}}"#);
        let expected_public = json!({
            "id": long_sub,
            "type": "error",
            "payload": [{
                "message": refusal.message(),
                "extensions": {"code": refusal.code(), "outcome": "refused"}
            }]
        })
        .to_string();
        let expected_marked_charge = expected_public.len() + 16;
        let old_next_charge = refusal_payload.len() + json_string_encoded_len(&long_sub) + 48;
        assert_eq!(expected_marked_charge, old_next_charge + 10);

        let payload = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(2_000)
        ));
        let (json_id_len, reserve_a) = one_shot_complete_reserve(&oneshot_id);
        let need_a = payload.len() + json_id_len + 48 + reserve_a;

        // Leave room for the old unmarked `next` charge + A, but NOT the marked
        // restored `error` charge + A.
        let free_target = old_next_charge + need_a + 2;
        assert!(free_target < expected_marked_charge + need_a);
        prefill_sink_to_exact_unsent(&sink, limit - free_target).await;

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw.into())),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_marked_charge,
            "queued subscription next carrying a document refusal with refusal_outcome enabled must charge the final marked error size"
        );

        forward_one_shot_next("A", payload, &sink, &state, limit).await;
        assert!(
            !state.borrow().operations.contains_key(&oneshot_id),
            "one-shot A must be refused with RESPONSE_BUFFER_EXCEEDED rather than admitted against an undercounted queue"
        );
        assert_eq!(state.borrow().reserved_complete_bytes, 0);

        let Ok(BridgeFrame::Message {
            message,
            raw_bytes,
            _queued,
        }) = rx.try_recv()
        else {
            panic!("expected restored document refusal to be queued as BridgeFrame::Message");
        };
        assert!(
            forward_queued_message(message, raw_bytes, _queued, &sink, &state, limit).await,
            "draining the restored marked refusal must succeed without closing 1008"
        );
        assert_ne!(state.borrow().phase, ConnectionPhase::Closed);
        assert_eq!(state.borrow().queue_bytes.get(), 0);
        assert_eq!(state.borrow().reserved_complete_bytes, 0);
        assert!(!state.borrow().operations.contains_key(&long_sub));

        let frames = decode_wire_frames(&sink);
        let Some(ws::Frame::Text(last_frame)) = frames.last() else {
            panic!("expected final frame to be the restored error text frame");
        };
        assert_eq!(last_frame.as_ref(), expected_public.as_bytes());

        // Non-refusal small `next` frame (carrying a subgraph `service`
        // extension) must NOT be restored and must remain `BridgeFrame::Next`
        // charged at its raw `next` size.
        let sub2 = "sub-subgraph-err".to_owned();
        state.borrow_mut().insert_operation(
            sub2.clone(),
            Operation {
                internal_id: "S".to_owned(),
                epoch,
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        let subgraph_payload = json!({
            "errors": [{
                "message": refusal.message(),
                "extensions": {"code": refusal.code(), "service": "products"}
            }]
        })
        .to_string();
        let subgraph_raw = format!(r#"{{"id":"S","type":"next","payload":{subgraph_payload}}}"#);
        let expected_next_charge = subgraph_payload.len() + json_string_encoded_len(&sub2) + 48;
        let (tx2, mut rx2) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx2,
                InternalFrame::Frame(ws::Frame::Text(subgraph_raw.into())),
                None,
                &state,
            )
            .is_none()
        );
        assert_eq!(state.borrow().queue_bytes.get(), expected_next_charge);
        assert!(matches!(rx2.try_recv(), Ok(BridgeFrame::Next { .. })));
        assert_eq!(state.borrow().queue_bytes.get(), 0);
    }

    #[ntex::test]
    async fn continuity_watch_returns_early_when_closed_between_ids() {
        struct PausingInternalSink {
            entered: RefCell<Option<hive_router::tokio::sync::oneshot::Sender<()>>>,
            resume: RefCell<Option<hive_router::tokio::sync::oneshot::Receiver<()>>>,
            sent: RefCell<Vec<String>>,
        }

        impl ControlSink for PausingInternalSink {
            async fn send_control(&self, message: ws::Message) -> bool {
                if let ws::Message::Text(text) = message {
                    self.sent.borrow_mut().push(text.to_string());
                }
                if let Some(tx) = self.entered.borrow_mut().take() {
                    let _ = tx.send(());
                }
                let rx = self.resume.borrow_mut().take();
                if let Some(rx) = rx {
                    let _ = rx.await;
                }
                true
            }
        }

        let state = operation_test_state(test_gateway());
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let watch_sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());
        // Separate PublicWsSink clone with its own ntex_ws::Codec, matching the
        // forward loop's sink so watch_sink's codec does not observe CLOSED.
        let forward_sink = watch_sink.clone();

        let (entered_tx, entered_rx) = hive_router::tokio::sync::oneshot::channel();
        let (resume_tx, resume_rx) = hive_router::tokio::sync::oneshot::channel();
        let internal = Rc::new(PausingInternalSink {
            entered: RefCell::new(Some(entered_tx)),
            resume: RefCell::new(Some(resume_rx)),
            sent: RefCell::new(Vec::new()),
        });

        let (done_tx, done_rx) = hive_router::tokio::sync::oneshot::channel();
        let ids = vec![
            ("sub-1".to_owned(), "L1".to_owned()),
            ("sub-2".to_owned(), "L2".to_owned()),
        ];
        {
            let internal = Rc::clone(&internal);
            let watch_sink = watch_sink.clone();
            let state = Rc::clone(&state);
            rt::spawn(async move {
                let completed =
                    notify_lost_subscriptions(ids, Some(internal.as_ref()), &watch_sink, &state)
                        .await;
                let _ = done_tx.send(completed);
            });
        }

        // Wait until the first continuity error has been encoded and the loop
        // is suspended on the internal complete send for sub-1.
        entered_rx.await.unwrap();
        let expected_first = continuity_error("sub-1").to_string();

        // Forward loop closes the connection via its own sink clone.
        close_stalled_connection(&forward_sink, &state).await;
        assert_eq!(state.borrow().phase, ConnectionPhase::Closed);
        let unsent_after_close = watch_sink.unsent_bytes();

        // Resume the internal send and let the continuity watch finish.
        resume_tx.send(()).unwrap();
        let completed = done_rx.await.unwrap();
        assert!(
            !completed,
            "continuity watch must return early once phase is Closed"
        );
        assert_eq!(
            watch_sink.unsent_bytes(),
            unsent_after_close,
            "continuity watch must not write any frame after Close"
        );
        assert_eq!(
            internal.sent.borrow().as_slice(),
            &[json!({"id": "L1", "type": "complete"}).to_string()]
        );

        let frames = decode_wire_frames(&watch_sink);
        assert_eq!(frames.len(), 2, "expected only sub-1 error and Close(1008)");
        match &frames[0] {
            ws::Frame::Text(text) => assert_eq!(text.as_ref(), expected_first.as_bytes()),
            other => panic!("expected first frame to be Text, got {other:?}"),
        }
        match &frames[1] {
            ws::Frame::Close(Some(reason)) => {
                assert_eq!(reason.code, ws::CloseCode::Policy);
                assert_eq!(
                    reason.description.as_deref(),
                    Some(STALLED_CLIENT_CLOSE_REASON)
                );
            }
            other => panic!("expected second frame to be Close(1008), got {other:?}"),
        }
    }

    #[ntex::test]
    async fn queued_subscription_error_with_refusal_outcome_off_charges_serialized_size() {
        let gateway = SubscriptionGateway::new(
            SubscriptionConfig::default().with_max_result_bytes(64 * 1024),
            Arc::new(UnusedAuthentication),
            InternalSubscriptionEndpoint::generate().unwrap(),
            "127.0.0.1:12345".parse().unwrap(),
            Arc::new(RouterMetrics::default()),
            None,
            false,
            DocumentLimits::default(),
            None,
            crate::drain::Drain::default(),
        );
        let state = operation_test_state(gateway);
        let limit = state.borrow().gateway.connection_result_text_limit_bytes();
        let epoch = state.borrow().gateway.internal.continuity.epoch();
        let long_sub = format!("sub-long-{}", "s".repeat(300));
        let oneshot_id = "oneshot-a".to_owned();
        {
            let mut s = state.borrow_mut();
            s.insert_operation(
                long_sub.clone(),
                Operation {
                    internal_id: "L".to_owned(),
                    epoch,
                    subscription: true,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
            s.insert_operation(
                oneshot_id.clone(),
                Operation {
                    internal_id: "A".to_owned(),
                    epoch,
                    subscription: false,
                    lost: false,
                    oversized_queued: false,
                    complete_reserve_bytes: 0,
                    continuity: None,
                    life: None,
                },
            );
        }
        let (_client, server) = hive_router::ntex::io::testing::IoTest::create();
        server.remote_buffer_cap(0);
        let server_io = hive_router::ntex::io::Io::new(server, SharedCfg::default());
        let sink = PublicWsSink::new(server_io.get_ref(), ntex_ws::Codec::new());

        // Scientific-notation number expands by 14 bytes when re-serialized:
        // `1e15` (4 bytes) -> `1000000000000000.0` (18 bytes).
        let raw = r#"{"id":"L","type":"error","payload":[{"message":"bad input","extensions":{"code":"BAD_USER_INPUT","limit":1e15}}]}"#;
        let mut expected_public: Value = serde_json::from_str(raw).unwrap();
        expected_public["id"] = Value::String(long_sub.clone());
        let expected_public_text = expected_public.to_string();
        let expected_serialized_charge = expected_public_text.len() + 16;
        let old_raw_charge =
            message_frame_bytes(raw.len(), Some("L"), json_string_encoded_len(&long_sub));
        assert_eq!(expected_serialized_charge, old_raw_charge + 14);

        let payload = hive_router::ntex::util::Bytes::from(format!(
            r#"{{"data":{{"v":"{}"}}}}"#,
            "p".repeat(2_000)
        ));
        let (json_id_len, reserve_a) = one_shot_complete_reserve(&oneshot_id);
        let need_a = payload.len() + json_id_len + 48 + reserve_a;

        // Leave room for the raw charge + A, but NOT the re-serialized charge + A.
        let free_target = old_raw_charge + need_a + 2;
        assert!(free_target < expected_serialized_charge + need_a);
        prefill_sink_to_exact_unsent(&sink, limit - free_target).await;

        let (tx, mut rx) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx,
                InternalFrame::Frame(ws::Frame::Text(raw.as_bytes().into())),
                Some(&sink),
                &state,
            )
            .is_none()
        );
        assert_eq!(
            state.borrow().queue_bytes.get(),
            expected_serialized_charge,
            "queued error frame with refusal_outcome off must charge its re-serialized length"
        );

        forward_one_shot_next("A", payload, &sink, &state, limit).await;
        assert!(
            !state.borrow().operations.contains_key(&oneshot_id),
            "one-shot A must be refused with RESPONSE_BUFFER_EXCEEDED rather than admitted against an undercounted queue"
        );
        assert_eq!(state.borrow().reserved_complete_bytes, 0);

        let Ok(BridgeFrame::Message {
            message,
            raw_bytes,
            _queued,
        }) = rx.try_recv()
        else {
            panic!("expected queued BridgeFrame::Message");
        };
        assert!(
            forward_queued_message(message, raw_bytes, _queued, &sink, &state, limit).await,
            "draining the re-serialized error frame must succeed without closing 1008"
        );
        assert_ne!(state.borrow().phase, ConnectionPhase::Closed);
        assert_eq!(state.borrow().queue_bytes.get(), 0);
        assert_eq!(state.borrow().reserved_complete_bytes, 0);
        assert!(!state.borrow().operations.contains_key(&long_sub));

        let frames = decode_wire_frames(&sink);
        let Some(ws::Frame::Text(last_frame)) = frames.last() else {
            panic!("expected final frame to be the error text frame");
        };
        assert_eq!(last_frame.as_ref(), expected_public_text.as_bytes());

        // A queued `complete` frame with extra raw whitespace is also charged
        // at its exact re-serialized length.
        let sub2 = "sub-complete".to_owned();
        state.borrow_mut().insert_operation(
            sub2.clone(),
            Operation {
                internal_id: "C".to_owned(),
                epoch,
                subscription: true,
                lost: false,
                oversized_queued: false,
                complete_reserve_bytes: 0,
                continuity: None,
                life: None,
            },
        );
        let padded_complete = r#"{   "id" : "C" ,   "type" : "complete"   }"#;
        let expected_complete_charge =
            json!({"id": sub2, "type": "complete"}).to_string().len() + 16;
        let (tx2, mut rx2) = hive_router::tokio::sync::mpsc::channel(8);
        assert!(
            enqueue_subscription_frame(
                &tx2,
                InternalFrame::Frame(ws::Frame::Text(padded_complete.as_bytes().into())),
                None,
                &state,
            )
            .is_none()
        );
        assert_eq!(state.borrow().queue_bytes.get(), expected_complete_charge);
        drop(rx2.try_recv().expect("queued complete"));
        assert_eq!(state.borrow().queue_bytes.get(), 0);
    }
}
