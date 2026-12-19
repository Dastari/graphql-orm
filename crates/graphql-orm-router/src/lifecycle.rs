use std::{
    collections::BTreeMap,
    fmt,
    sync::Arc,
    time::{Duration, SystemTime},
};

use arc_swap::ArcSwap;
use futures::{StreamExt as _, lock::Mutex};
use graphql_orm_router_protocol::{RootOperationType, SubgraphDescriptor};
use hive_router::plugins::hooks::on_supergraph_load::SupergraphOptions;
use reqwest::{Client, StatusCode, header::IF_NONE_MATCH};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    NetworkPolicy, RouterError, RouterErrorKind, StaticSubgraph,
    auth::AuthorizationCatalog,
    federation::{
        ActiveGraph, CandidateSubgraph, FederationError, build_active_graph_with_options,
    },
    http_body::{FetchError, USER_AGENT, fetch_bounded},
    metrics::{RouterMetrics, RouterMetricsSnapshot},
    network::EndpointValidation,
    node_lookup::NodeLookupConfig,
    server::ActiveGraphIdentity,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct FetchLimits {
    pub(crate) max_sdl_bytes: usize,
    pub(crate) max_descriptor_bytes: usize,
    pub(crate) max_extension_payload_bytes: usize,
}

const MAX_ADMISSION_ATTEMPTS: usize = 256;
/// Maximum number of subgraph refresh fetches executed concurrently in one round.
const MAX_CONCURRENT_REFRESH_FETCHES: usize = 16;

/// Durable source category for one process-local subgraph record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SubgraphSourceKind {
    /// Rebuilt from `RouterConfig` on every process start.
    Static,
    /// Process-local registration that must re-register after restart.
    Dynamic,
}

/// Current admission state of one known subgraph.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SubgraphRuntimeState {
    /// Known configuration has not yet entered a complete candidate.
    Registered,
    /// A changed input is being evaluated.
    Candidate,
    /// The last-known-good input participates in the active graph.
    Active,
    /// A refresh failed; the last-known-good input remains active.
    Unhealthy,
    /// A changed candidate was rejected; the last-known-good input remains active.
    Rejected,
    /// An explicit removal succeeded and polling is disabled for this process.
    Disabled,
}

/// Safe process-local status for one configured subgraph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SubgraphStatus {
    name: String,
    id: Option<String>,
    source_kind: SubgraphSourceKind,
    state: SubgraphRuntimeState,
    active: bool,
    active_fingerprint: Option<String>,
    observed_fingerprint: Option<String>,
    last_error: Option<String>,
    last_successful_refresh: Option<SystemTime>,
}

impl SubgraphStatus {
    /// Configured stable subgraph name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Stable protocol identity when the source publishes a descriptor.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Whether configuration or a process-local registration owns the source.
    pub fn source_kind(&self) -> SubgraphSourceKind {
        self.source_kind
    }

    /// Most recent admission or health state.
    pub fn state(&self) -> SubgraphRuntimeState {
        self.state
    }

    /// Whether the last-known-good input participates in the active graph.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Canonical router-relevant fingerprint of the active input.
    pub fn active_fingerprint(&self) -> Option<&str> {
        self.active_fingerprint.as_deref()
    }

    /// Canonical fingerprint most recently observed from a rejected candidate.
    pub fn observed_fingerprint(&self) -> Option<&str> {
        self.observed_fingerprint.as_deref()
    }

    /// Redacted latest fetch or admission diagnostic.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Last time this source completed an unchanged or activated refresh.
    pub fn last_successful_refresh(&self) -> Option<SystemTime> {
        self.last_successful_refresh
    }
}

/// Safe process-local graph and subgraph lifecycle status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RouterStatus {
    active_graph: ActiveGraphIdentity,
    subgraphs: Vec<SubgraphStatus>,
    last_successful_composition: SystemTime,
    last_composition_error: Option<String>,
    last_persisted_documents_error: Option<String>,
}

impl RouterStatus {
    /// Identity of the complete executable graph currently selected by new work.
    pub fn active_graph(&self) -> &ActiveGraphIdentity {
        &self.active_graph
    }

    /// Deterministically ordered known subgraph states.
    pub fn subgraphs(&self) -> &[SubgraphStatus] {
        &self.subgraphs
    }

    /// Last time a complete executable graph was successfully constructed.
    pub fn last_successful_composition(&self) -> SystemTime {
        self.last_successful_composition
    }

    /// Safe latest composition or runtime rejection diagnostic, if any.
    ///
    /// Persisted-document snapshot failures are reported separately through
    /// [`Self::last_persisted_documents_error`].
    pub fn last_composition_error(&self) -> Option<&str> {
        self.last_composition_error.as_deref()
    }

    /// Latest candidate snapshot-verification failure, cleared by successful
    /// admission or a later composition failure. Snapshot errors are retried
    /// instead of memoizing the fetched schema as rejected.
    pub fn last_persisted_documents_error(&self) -> Option<&str> {
        self.last_persisted_documents_error.as_deref()
    }
}

/// Result of one serialized conditional refresh round.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum SchemaRefreshOutcome {
    /// No router-relevant input changed; fetch health may still have recovered.
    Unchanged,
    /// A complete changed candidate was admitted atomically.
    Activated,
    /// Changed input was observed but the complete candidate was rejected.
    Rejected,
}

/// Process-local control handle for refresh, removal, and safe status.
#[derive(Clone)]
pub struct RouterHandle {
    lifecycle: Arc<GraphLifecycle>,
}

impl fmt::Debug for RouterHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RouterHandle(..)")
    }
}

impl RouterHandle {
    pub(crate) fn new(lifecycle: Arc<GraphLifecycle>) -> Self {
        Self { lifecycle }
    }

    /// Forces one serialized conditional refresh of every enabled subgraph.
    pub async fn refresh(&self) -> Result<SchemaRefreshOutcome, RouterError> {
        self.lifecycle.refresh().await
    }

    /// Explicitly removes one subgraph through complete candidate admission.
    ///
    /// Failure preserves the exact active graph. Successful removal is
    /// process-local; static configuration restores the subgraph on restart.
    /// This in-process handle may remove static subgraphs. The administrative
    /// `DELETE /_router/subgraphs/{name}` endpoint removes only dynamic ones.
    pub async fn remove_subgraph(&self, name: &str) -> Result<ActiveGraphIdentity, RouterError> {
        self.lifecycle.remove_subgraph(name).await
    }

    /// Returns safe lifecycle state without credentials, SDL, or variables.
    pub async fn status(&self) -> RouterStatus {
        self.lifecycle.status().await
    }

    /// Returns a point-in-time process-local metrics snapshot.
    pub fn metrics(&self) -> RouterMetricsSnapshot {
        self.lifecycle.metrics().snapshot()
    }

    /// Returns point-in-time counters for each configured byte route, in
    /// configuration order. Empty when no byte route is configured.
    pub fn byte_route_metrics(&self) -> Vec<crate::ByteRouteMetricsSnapshot> {
        self.lifecycle.metrics().byte_route_snapshots()
    }

    /// Returns whether this process currently owns a complete active graph.
    pub fn is_ready(&self) -> bool {
        true
    }
}

pub(crate) struct ActiveRouterGraph {
    pub(crate) graph: Arc<ActiveGraph>,
    pub(crate) authorization: Option<Arc<AuthorizationCatalog>>,
    pub(crate) execution_targets: Arc<ExecutionTargets>,
}

/// A [`SubgraphDescriptor`] validated against a bounded
/// `max_extension_payload_bytes` policy.
#[derive(Clone, Debug)]
pub(crate) struct ValidatedSubgraphDescriptor {
    descriptor: SubgraphDescriptor,
    max_extension_payload_bytes: usize,
}

impl ValidatedSubgraphDescriptor {
    pub(crate) fn from_json_compatible(
        json: &str,
        max_extension_payload_bytes: usize,
    ) -> Result<Self, graphql_orm_router_protocol::ProtocolError> {
        let descriptor = SubgraphDescriptor::from_json_compatible_with_max_extension_payload_bytes(
            json,
            max_extension_payload_bytes,
        )?;
        Ok(Self {
            descriptor,
            max_extension_payload_bytes,
        })
    }

    #[cfg(test)]
    pub(crate) fn validate(
        descriptor: SubgraphDescriptor,
        max_extension_payload_bytes: usize,
    ) -> Result<Self, graphql_orm_router_protocol::ProtocolError> {
        descriptor
            .validate_compatible_with_max_extension_payload_bytes(max_extension_payload_bytes)?;
        Ok(Self {
            descriptor,
            max_extension_payload_bytes,
        })
    }

    pub(crate) fn descriptor(&self) -> &SubgraphDescriptor {
        &self.descriptor
    }

    pub(crate) fn revalidate_for_limit(
        &self,
        max_extension_payload_bytes: usize,
    ) -> Result<(), graphql_orm_router_protocol::ProtocolError> {
        let effective_limit = self
            .max_extension_payload_bytes
            .min(max_extension_payload_bytes);
        self.descriptor
            .validate_compatible_with_max_extension_payload_bytes(effective_limit)
    }
}

#[derive(Clone)]
pub(crate) struct FetchedSubgraph {
    pub(crate) candidate: CandidateSubgraph,
    pub(crate) descriptor: Option<ValidatedSubgraphDescriptor>,
    sdl_etag: Option<String>,
    descriptor_etag: Option<String>,
    fingerprint: String,
}

impl FetchedSubgraph {
    pub(crate) fn from_dynamic_parts(
        config: &StaticSubgraph,
        sdl: String,
        descriptor: ValidatedSubgraphDescriptor,
        sdl_etag: Option<String>,
        descriptor_etag: Option<String>,
    ) -> Result<Self, RouterError> {
        if sdl.trim().is_empty() {
            return Err(RouterError::new(
                RouterErrorKind::SchemaFetch,
                format!("SDL for subgraph `{}` is empty", config.name),
            ));
        }
        let fingerprint = canonical_input_fingerprint(&sdl, Some(descriptor.descriptor()))?;
        Ok(Self {
            candidate: CandidateSubgraph::new(&config.name, &config.graphql_url, &sdl),
            descriptor: Some(descriptor),
            sdl_etag,
            descriptor_etag,
            fingerprint,
        })
    }

    #[cfg(test)]
    pub(crate) fn for_test_sdl(config: &StaticSubgraph, sdl: &str) -> Self {
        let fingerprint = canonical_input_fingerprint(sdl, None).unwrap();
        Self {
            candidate: CandidateSubgraph::new(&config.name, &config.graphql_url, sdl),
            descriptor: None,
            sdl_etag: None,
            descriptor_etag: None,
            fingerprint,
        }
    }
}

#[derive(Clone)]
struct SourceRecord {
    /// Changes whenever the record is replaced, so a refresh round that
    /// fetched an older record never publishes over its replacement.
    generation: u64,
    config: StaticSubgraph,
    fetched: FetchedSubgraph,
    observed: Option<FetchedSubgraph>,
    client: Option<Client>,
    source_kind: SubgraphSourceKind,
    execution_policy: Option<Arc<NetworkPolicy>>,
    state: SubgraphRuntimeState,
    active: bool,
    observed_fingerprint: Option<String>,
    last_error: Option<String>,
    last_successful_refresh: Option<SystemTime>,
}

#[derive(Clone)]
struct AdmissionAttempt {
    id: String,
    state: SubgraphRuntimeState,
    last_error: Option<String>,
    sequence: u64,
}

struct LifecycleState {
    sources: BTreeMap<String, SourceRecord>,
    next_generation: u64,
    admission_attempts: BTreeMap<String, AdmissionAttempt>,
    next_admission_sequence: u64,
    last_successful_composition: SystemTime,
    last_composition_error: Option<String>,
    last_persisted_documents_error: Option<String>,
}

/// Admitted endpoint and network policy of one dynamic source.
#[derive(Clone)]
struct ExecutionTarget {
    endpoint: String,
    policy: Arc<NetworkPolicy>,
    validation: EndpointValidation,
}

impl ExecutionTarget {
    fn new(endpoint: String, policy: Arc<NetworkPolicy>) -> Self {
        let validation = policy.classify_execution_endpoint(&endpoint);
        Self {
            endpoint,
            policy,
            validation,
        }
    }
}

/// Execution targets pinned to one immutable [`ActiveRouterGraph`].
/// `None` marks a static source; `Some` carries a dynamic source's admitted
/// endpoint and network policy.
#[derive(Clone, Default)]
pub(crate) struct ExecutionTargets(BTreeMap<String, Option<ExecutionTarget>>);

impl ExecutionTargets {
    /// A later dynamic registration cannot inherit a removed static target's
    /// private transport, even if it advertises the same URL.
    pub(crate) fn is_static(&self, name: &str) -> bool {
        matches!(self.0.get(name), Some(None))
    }

    pub(crate) async fn validate(&self, name: &str, endpoint: &str) -> Result<(), RouterError> {
        let Some(target) = self.0.get(name) else {
            return Err(RouterError::new(
                RouterErrorKind::NetworkPolicy,
                "subgraph execution target is not registered",
            ));
        };
        let Some(target) = target else {
            return Ok(());
        };
        if target.endpoint != endpoint {
            return Err(RouterError::new(
                RouterErrorKind::NetworkPolicy,
                "dynamic GraphQL endpoint changed after admission",
            ));
        }
        match &target.validation {
            EndpointValidation::ValidatedIpLiteral => Ok(()),
            EndpointValidation::Domain { host, port } => {
                target
                    .policy
                    .validate_domain(host, *port, "dynamic GraphQL endpoint")
                    .await
            }
            EndpointValidation::FullResolve => target
                .policy
                .resolve_url(endpoint, "dynamic GraphQL endpoint")
                .await
                .map(|_| ()),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct GraphOptions {
    pub(crate) hive: SupergraphOptions,
    pub(crate) persisted_documents: Option<crate::persisted::PersistedDocuments>,
}

impl GraphOptions {
    fn verify_manifest(&self) -> Result<(), RouterError> {
        if let Some(documents) = &self.persisted_documents {
            documents.verify_snapshot().map_err(|error| {
                RouterError::new(RouterErrorKind::PersistedDocuments, error.to_string())
            })?;
        }
        Ok(())
    }
}

pub(crate) struct GraphLifecycle {
    active: ArcSwap<ActiveRouterGraph>,
    /// Protects process-local subgraph records and status metadata. Network
    /// fetches and blocking candidate composition never hold this lock.
    /// Lock order: `refresh_round -> composition_lock -> state`.
    state: Mutex<LifecycleState>,
    /// Serializes candidate graph composition and publication across `refresh`,
    /// `remove`, and `register_dynamic` without holding `state` across
    /// `spawn_blocking`.
    composition_lock: Mutex<()>,
    /// Serializes refresh rounds, including their network I/O.
    refresh_round: Mutex<()>,
    client: Client,
    fetch_limits: FetchLimits,
    refresh_attempts: usize,
    retry_delay: Duration,
    poll_interval: Duration,
    authorization_required: bool,
    subscriptions_enabled: bool,
    graph_options: GraphOptions,
    node_lookup: Option<NodeLookupConfig>,
    metrics: Arc<RouterMetrics>,
    #[cfg(test)]
    panic_next_refresh: std::sync::atomic::AtomicBool,
}

impl GraphLifecycle {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        subgraphs: &[StaticSubgraph],
        fetched: Vec<FetchedSubgraph>,
        client: Client,
        fetch_limits: FetchLimits,
        refresh_attempts: usize,
        retry_delay: Duration,
        poll_interval: Duration,
        authorization_required: bool,
        subscriptions_enabled: bool,
        graph_options: GraphOptions,
        node_lookup: Option<NodeLookupConfig>,
    ) -> Result<Arc<Self>, RouterError> {
        if subgraphs.len() != fetched.len()
            || subgraphs
                .iter()
                .zip(&fetched)
                .any(|(config, input)| config.name != input.candidate.name)
        {
            return Err(RouterError::new(
                RouterErrorKind::InvalidConfiguration,
                "fetched subgraph inputs do not match configured sources",
            ));
        }
        let initial_targets = ExecutionTargets(
            subgraphs
                .iter()
                .map(|config| (config.name.clone(), None))
                .collect(),
        );
        let graph = build_snapshot(
            fetched.iter().map(|input| &input.candidate),
            fetched.iter().filter_map(|input| input.descriptor.as_ref()),
            1,
            authorization_required,
            subscriptions_enabled,
            fetch_limits.max_extension_payload_bytes,
            &graph_options,
            node_lookup.as_ref(),
            initial_targets,
        )?;
        let now = SystemTime::now();
        let metrics = Arc::new(RouterMetrics::default());
        metrics.graph_activated(graph.graph.version);
        metrics.composition_success();
        let sources = subgraphs
            .iter()
            .cloned()
            .zip(fetched)
            .zip(0..)
            .map(|((config, fetched), generation)| {
                (
                    config.name.clone(),
                    SourceRecord {
                        generation,
                        config,
                        fetched,
                        observed: None,
                        client: None,
                        source_kind: SubgraphSourceKind::Static,
                        execution_policy: None,
                        state: SubgraphRuntimeState::Active,
                        active: true,
                        observed_fingerprint: None,
                        last_error: None,
                        last_successful_refresh: Some(now),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
        Ok(Arc::new(Self {
            active: ArcSwap::from(graph),
            state: Mutex::new(LifecycleState {
                next_generation: sources.len() as u64,
                sources,
                admission_attempts: BTreeMap::new(),
                next_admission_sequence: 0,
                last_successful_composition: now,
                last_composition_error: None,
                last_persisted_documents_error: None,
            }),
            composition_lock: Mutex::new(()),
            refresh_round: Mutex::new(()),
            client,
            fetch_limits,
            refresh_attempts,
            retry_delay,
            poll_interval,
            authorization_required,
            subscriptions_enabled,
            graph_options,
            node_lookup,
            metrics,
            #[cfg(test)]
            panic_next_refresh: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    #[cfg(test)]
    pub(crate) fn panic_next_refresh(&self) {
        self.panic_next_refresh
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn load(&self) -> Arc<ActiveRouterGraph> {
        self.active.load_full()
    }

    pub(crate) fn poll_interval(&self) -> Duration {
        self.poll_interval
    }

    pub(crate) fn metrics(&self) -> Arc<RouterMetrics> {
        self.metrics.clone()
    }

    pub(crate) async fn refresh(&self) -> Result<SchemaRefreshOutcome, RouterError> {
        self.metrics.schema_refresh();
        // Rounds stay serialized, but the lifecycle state is released while
        // they fetch, so status, removal, registration, and subgraph execution
        // never wait for a slow schema endpoint.
        let _round = self.refresh_round.lock().await;
        #[cfg(test)]
        assert!(
            !self
                .panic_next_refresh
                .swap(false, std::sync::atomic::Ordering::AcqRel),
            "synthetic schema refresh failure"
        );
        let enabled = {
            let state = self.state.lock().await;
            state
                .sources
                .iter()
                .filter(|(_, source)| source.active)
                .map(|(name, source)| {
                    (
                        name.clone(),
                        source.generation,
                        source.config.clone(),
                        source.observed.as_ref().unwrap_or(&source.fetched).clone(),
                        source.client.clone(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let mut successful = BTreeMap::new();
        let mut failures = BTreeMap::new();
        let mut fetches = futures::stream::iter(enabled)
            .map(|(name, generation, config, previous, client)| async move {
                let result = self
                    .fetch_with_retries(client.as_ref().unwrap_or(&self.client), &config, &previous)
                    .await;
                (name, generation, result)
            })
            .buffer_unordered(MAX_CONCURRENT_REFRESH_FETCHES);
        while let Some((name, generation, result)) = fetches.next().await {
            match result {
                Ok(fetched) => {
                    successful.insert(name, (generation, fetched));
                }
                Err(error) => {
                    failures.insert(name, (generation, error.to_string()));
                }
            }
        }

        let _compose = self.composition_lock.lock().await;
        let now = SystemTime::now();
        let (changed, candidate_inputs, candidate_targets, next_version) = {
            let mut state = self.state.lock().await;
            // A source removed or replaced while this round fetched keeps the
            // newer decision; its stale result is discarded.
            fn fetched_source<'a>(
                state: &'a mut LifecycleState,
                name: &str,
                generation: u64,
            ) -> Option<&'a mut SourceRecord> {
                state
                    .sources
                    .get_mut(name)
                    .filter(|source| source.active && source.generation == generation)
            }
            for (name, (generation, error)) in failures {
                if let Some(source) = fetched_source(&mut state, &name, generation) {
                    source.state = SubgraphRuntimeState::Unhealthy;
                    source.last_error = Some(error);
                }
            }

            let mut changed = BTreeMap::new();
            for (name, (generation, fetched)) in successful {
                let Some(source) = fetched_source(&mut state, &name, generation) else {
                    continue;
                };
                if fetched.fingerprint == source.fetched.fingerprint {
                    source.fetched.sdl_etag = fetched.sdl_etag;
                    source.fetched.descriptor_etag = fetched.descriptor_etag;
                    source.observed = None;
                    source.state = SubgraphRuntimeState::Active;
                    source.observed_fingerprint = None;
                    source.last_error = None;
                    source.last_successful_refresh = Some(now);
                } else if source
                    .observed
                    .as_ref()
                    .is_some_and(|observed| observed.fingerprint == fetched.fingerprint)
                {
                    source.observed = Some(fetched);
                    source.state = SubgraphRuntimeState::Rejected;
                    source.last_successful_refresh = Some(now);
                } else {
                    changed.insert(name, fetched);
                }
            }
            if changed.is_empty() {
                return Ok(SchemaRefreshOutcome::Unchanged);
            }

            let next_version = self.active.load().graph.version.saturating_add(1);
            let candidate_inputs = state
                .sources
                .iter()
                .filter(|(_, source)| source.active)
                .map(|(name, source)| changed.get(name).unwrap_or(&source.fetched))
                .cloned()
                .collect::<Vec<_>>();
            let candidate_targets = active_execution_targets(&state.sources, None);
            (changed, candidate_inputs, candidate_targets, next_version)
        };

        let candidate = build_snapshot_async(
            candidate_inputs,
            next_version,
            self.authorization_required,
            self.subscriptions_enabled,
            self.fetch_limits.max_extension_payload_bytes,
            self.graph_options.clone(),
            self.node_lookup.clone(),
            candidate_targets,
        )
        .await;

        let mut state = self.state.lock().await;
        let candidate = match candidate {
            Ok(candidate) => candidate,
            Err(error) => {
                let details = error.to_string();
                let rejected_count = changed.len();
                for (name, fetched) in changed {
                    if let Some(source) = state.sources.get_mut(&name) {
                        source.state = SubgraphRuntimeState::Rejected;
                        if error.kind() == RouterErrorKind::PersistedDocuments {
                            source.observed_fingerprint = None;
                            source.observed = None;
                        } else {
                            source.observed_fingerprint = Some(fetched.fingerprint.clone());
                            source.observed = Some(fetched);
                        }
                        source.last_error = Some(details.clone());
                    }
                }
                self.record_candidate_error(&mut state, &error);
                self.metrics.subgraphs_rejected(rejected_count);
                return Ok(SchemaRefreshOutcome::Rejected);
            }
        };

        for (name, fetched) in changed {
            if let Some(source) = state.sources.get_mut(&name) {
                source.fetched = fetched;
                source.observed = None;
                source.state = SubgraphRuntimeState::Active;
                source.observed_fingerprint = None;
                source.last_error = None;
                source.last_successful_refresh = Some(now);
            }
        }
        self.metrics.graph_activated(candidate.graph.version);
        self.active.store(candidate);
        self.metrics.composition_success();
        state.last_successful_composition = now;
        state.last_composition_error = None;
        state.last_persisted_documents_error = None;
        Ok(SchemaRefreshOutcome::Activated)
    }

    pub(crate) async fn remove_subgraph(
        &self,
        name: &str,
    ) -> Result<ActiveGraphIdentity, RouterError> {
        self.remove(name, true).await
    }

    /// Removes only a process-local dynamic registration. Static sources
    /// belong to router configuration, which the administrative surface
    /// cannot change.
    pub(crate) async fn remove_dynamic_subgraph(
        &self,
        name: &str,
    ) -> Result<ActiveGraphIdentity, RouterError> {
        self.remove(name, false).await
    }

    async fn remove(
        &self,
        name: &str,
        static_allowed: bool,
    ) -> Result<ActiveGraphIdentity, RouterError> {
        let _compose = self.composition_lock.lock().await;
        let (inputs, candidate_targets, next_version) = {
            let state = self.state.lock().await;
            let Some(source) = state.sources.get(name) else {
                return Err(RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    format!("unknown subgraph `{name}`"),
                ));
            };
            if !static_allowed && source.source_kind == SubgraphSourceKind::Static {
                return Err(RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    format!("static subgraph `{name}` can be removed only by the hosting process"),
                ));
            }
            if !source.active {
                return Err(RouterError::new(
                    RouterErrorKind::InvalidConfiguration,
                    format!("subgraph `{name}` is already disabled"),
                ));
            }
            let inputs = state
                .sources
                .iter()
                .filter(|(candidate, source)| source.active && candidate.as_str() != name)
                .map(|(_, source)| source.fetched.clone())
                .collect::<Vec<_>>();
            let next_version = self.active.load().graph.version.saturating_add(1);
            let candidate_targets = active_execution_targets(&state.sources, Some(name));
            (inputs, candidate_targets, next_version)
        };
        let candidate = build_snapshot_async(
            inputs,
            next_version,
            self.authorization_required,
            self.subscriptions_enabled,
            self.fetch_limits.max_extension_payload_bytes,
            self.graph_options.clone(),
            self.node_lookup.clone(),
            candidate_targets,
        )
        .await;
        let mut state = self.state.lock().await;
        let candidate = match candidate {
            Ok(candidate) => candidate,
            Err(error) => {
                let details = error.to_string();
                if let Some(source) = state.sources.get_mut(name) {
                    source.state = SubgraphRuntimeState::Rejected;
                    source.last_error = Some(details.clone());
                }
                self.record_candidate_error(&mut state, &error);
                self.metrics.subgraphs_rejected(1);
                return Err(error);
            }
        };
        if let Some(source) = state.sources.get_mut(name) {
            source.active = false;
            source.observed = None;
            source.state = SubgraphRuntimeState::Disabled;
            source.observed_fingerprint = None;
            source.last_error = None;
        }
        let identity = ActiveGraphIdentity::from(candidate.graph.as_ref());
        self.metrics.graph_activated(candidate.graph.version);
        self.active.store(candidate);
        self.metrics.composition_success();
        state.last_successful_composition = SystemTime::now();
        state.last_composition_error = None;
        state.last_persisted_documents_error = None;
        Ok(identity)
    }

    pub(crate) async fn register_dynamic(
        &self,
        config: StaticSubgraph,
        fetched: FetchedSubgraph,
        client: Client,
        execution_policy: NetworkPolicy,
    ) -> Result<ActiveGraphIdentity, RouterError> {
        let _compose = self.composition_lock.lock().await;
        let execution_policy = Arc::new(execution_policy);
        let (inputs, candidate_targets, next_version) = {
            let state = self.state.lock().await;
            if state
                .sources
                .get(&config.name)
                .is_some_and(|source| source.active)
            {
                return Err(RouterError::new(
                    RouterErrorKind::Registration,
                    format!("subgraph `{}` is already active", config.name),
                ));
            }
            if fetched.candidate.name != config.name {
                return Err(RouterError::new(
                    RouterErrorKind::Registration,
                    "dynamic candidate identity does not match its registration",
                ));
            }
            let next_version = self.active.load().graph.version.saturating_add(1);
            let mut inputs = state
                .sources
                .values()
                .filter(|source| source.active)
                .map(|source| source.fetched.clone())
                .collect::<Vec<_>>();
            inputs.push(fetched.clone());
            let mut candidate_targets = active_execution_targets(&state.sources, None);
            candidate_targets.0.insert(
                config.name.clone(),
                Some(ExecutionTarget::new(
                    config.graphql_url.clone(),
                    execution_policy.clone(),
                )),
            );
            (inputs, candidate_targets, next_version)
        };
        let candidate = build_snapshot_async(
            inputs,
            next_version,
            self.authorization_required,
            self.subscriptions_enabled,
            self.fetch_limits.max_extension_payload_bytes,
            self.graph_options.clone(),
            self.node_lookup.clone(),
            candidate_targets,
        )
        .await;
        let mut state = self.state.lock().await;
        state.admission_attempts.remove(&config.name);
        let now = SystemTime::now();
        let name = fetched.candidate.name.clone();
        let fingerprint = fetched.fingerprint.clone();
        let generation = state.next_generation;
        state.next_generation += 1;
        let record = |state, active, observed_fingerprint, last_error| SourceRecord {
            generation,
            config,
            fetched,
            observed: None,
            client: Some(client),
            source_kind: SubgraphSourceKind::Dynamic,
            execution_policy: Some(execution_policy),
            state,
            active,
            observed_fingerprint,
            last_error,
            last_successful_refresh: active.then_some(now),
        };
        let candidate = match candidate {
            Ok(candidate) => candidate,
            Err(error) => {
                let details = error.to_string();
                state.sources.insert(
                    name,
                    record(
                        SubgraphRuntimeState::Rejected,
                        false,
                        (error.kind() != RouterErrorKind::PersistedDocuments)
                            .then_some(fingerprint),
                        Some(details.clone()),
                    ),
                );
                self.record_candidate_error(&mut state, &error);
                return Err(error);
            }
        };
        state
            .sources
            .insert(name, record(SubgraphRuntimeState::Active, true, None, None));
        let identity = ActiveGraphIdentity::from(candidate.graph.as_ref());
        self.metrics.graph_activated(candidate.graph.version);
        self.active.store(candidate);
        self.metrics.composition_success();
        state.last_successful_composition = now;
        state.last_composition_error = None;
        state.last_persisted_documents_error = None;
        Ok(identity)
    }

    pub(crate) async fn record_registration_candidate(&self, name: &str, id: &str) {
        self.record_registration_state(name, id, SubgraphRuntimeState::Candidate)
            .await;
    }

    pub(crate) async fn record_registration(&self, name: &str, id: &str) {
        self.record_registration_state(name, id, SubgraphRuntimeState::Registered)
            .await;
    }

    async fn record_registration_state(
        &self,
        name: &str,
        id: &str,
        registration_state: SubgraphRuntimeState,
    ) {
        let mut state = self.state.lock().await;
        if let Some(source) = state.sources.get_mut(name) {
            if !source.active {
                source.state = registration_state;
                source.observed_fingerprint = None;
                source.last_error = None;
            }
            state.admission_attempts.remove(name);
            return;
        }
        insert_admission_attempt(&mut state, name, id, registration_state, None);
    }

    pub(crate) async fn record_registration_rejected(
        &self,
        name: &str,
        id: &str,
        error: &RouterError,
    ) {
        self.metrics.subgraphs_rejected(1);
        let mut state = self.state.lock().await;
        if let Some(source) = state.sources.get_mut(name) {
            if !source.active {
                source.state = SubgraphRuntimeState::Rejected;
                source.last_error = Some(error.to_string());
            }
            state.admission_attempts.remove(name);
            return;
        }
        insert_admission_attempt(
            &mut state,
            name,
            id,
            SubgraphRuntimeState::Rejected,
            Some(error.to_string()),
        );
    }

    #[cfg(test)]
    pub(crate) async fn validate_execution_target(
        &self,
        name: &str,
        endpoint: &str,
    ) -> Result<(), RouterError> {
        self.active
            .load_full()
            .execution_targets
            .validate(name, endpoint)
            .await
    }

    pub(crate) async fn status(&self) -> RouterStatus {
        let state = self.state.lock().await;
        let active = self.active.load_full();
        let mut subgraphs = state
            .sources
            .iter()
            .map(|(name, source)| SubgraphStatus {
                name: name.clone(),
                id: source
                    .fetched
                    .descriptor
                    .as_ref()
                    .map(|descriptor| descriptor.descriptor().subgraph.id.as_str().to_owned()),
                source_kind: source.source_kind,
                state: source.state,
                active: source.active,
                active_fingerprint: source.active.then(|| source.fetched.fingerprint.clone()),
                observed_fingerprint: source.observed_fingerprint.clone(),
                last_error: source.last_error.clone(),
                last_successful_refresh: source.last_successful_refresh,
            })
            .collect::<Vec<_>>();
        subgraphs.extend(
            state
                .admission_attempts
                .iter()
                .filter(|(name, _)| !state.sources.contains_key(*name))
                .map(|(name, attempt)| SubgraphStatus {
                    name: name.clone(),
                    id: Some(attempt.id.clone()),
                    source_kind: SubgraphSourceKind::Dynamic,
                    state: attempt.state,
                    active: false,
                    active_fingerprint: None,
                    observed_fingerprint: None,
                    last_error: attempt.last_error.clone(),
                    last_successful_refresh: None,
                }),
        );
        subgraphs.sort_by(|left, right| left.name.cmp(&right.name));
        RouterStatus {
            active_graph: ActiveGraphIdentity::from(active.graph.as_ref()),
            subgraphs,
            last_successful_composition: state.last_successful_composition,
            last_composition_error: state.last_composition_error.clone(),
            last_persisted_documents_error: state.last_persisted_documents_error.clone(),
        }
    }

    fn record_candidate_error(&self, state: &mut LifecycleState, error: &RouterError) {
        let snapshot_error = error.kind() == RouterErrorKind::PersistedDocuments;
        state.last_persisted_documents_error = snapshot_error.then(|| error.to_string());
        state.last_composition_error = (!snapshot_error).then(|| error.to_string());
        if !snapshot_error {
            self.metrics.composition_failure();
        }
    }

    async fn fetch_with_retries(
        &self,
        client: &Client,
        config: &StaticSubgraph,
        previous: &FetchedSubgraph,
    ) -> Result<FetchedSubgraph, RouterError> {
        let mut last_error = None;
        for attempt in 0..self.refresh_attempts {
            match fetch_refresh(client, config, previous, self.fetch_limits).await {
                Ok(fetched) => return Ok(fetched),
                Err(error) => last_error = Some(error),
            }
            if attempt + 1 < self.refresh_attempts && !self.retry_delay.is_zero() {
                hive_router::tokio::time::sleep(self.retry_delay).await;
            }
        }
        Err(last_error.expect("at least one refresh attempt is configured"))
    }
}

fn insert_admission_attempt(
    state: &mut LifecycleState,
    name: &str,
    id: &str,
    attempt_state: SubgraphRuntimeState,
    last_error: Option<String>,
) {
    if !state.admission_attempts.contains_key(name)
        && state.admission_attempts.len() >= MAX_ADMISSION_ATTEMPTS
        && let Some(evict) = state
            .admission_attempts
            .iter()
            .min_by_key(|(_, entry)| {
                (
                    entry.state != SubgraphRuntimeState::Rejected,
                    entry.sequence,
                )
            })
            .map(|(key, _)| key.clone())
    {
        state.admission_attempts.remove(&evict);
    }
    let sequence = state.next_admission_sequence;
    state.next_admission_sequence = state.next_admission_sequence.wrapping_add(1);
    state.admission_attempts.insert(
        name.to_owned(),
        AdmissionAttempt {
            id: id.to_owned(),
            state: attempt_state,
            last_error,
            sequence,
        },
    );
}

fn active_execution_targets(
    sources: &BTreeMap<String, SourceRecord>,
    excluding: Option<&str>,
) -> ExecutionTargets {
    ExecutionTargets(
        sources
            .iter()
            .filter(|(name, source)| source.active && excluding != Some(name.as_str()))
            .map(|(name, source)| {
                let target = source.execution_policy.as_ref().map(|policy| {
                    ExecutionTarget::new(source.config.graphql_url.clone(), policy.clone())
                });
                (name.clone(), target)
            })
            .collect(),
    )
}

pub(crate) async fn fetch_initial(
    client: &Client,
    subgraph: &StaticSubgraph,
    limits: FetchLimits,
) -> Result<FetchedSubgraph, RouterError> {
    fetch_pair(client, subgraph, None, limits).await
}

async fn fetch_refresh(
    client: &Client,
    subgraph: &StaticSubgraph,
    previous: &FetchedSubgraph,
    limits: FetchLimits,
) -> Result<FetchedSubgraph, RouterError> {
    fetch_pair(client, subgraph, Some(previous), limits).await
}

async fn fetch_pair(
    client: &Client,
    subgraph: &StaticSubgraph,
    previous: Option<&FetchedSubgraph>,
    limits: FetchLimits,
) -> Result<FetchedSubgraph, RouterError> {
    let sdl_future = fetch_conditional(
        client,
        &subgraph.sdl_url,
        &subgraph.schema_headers,
        "application/graphql, text/plain;q=0.9",
        previous.and_then(|input| input.sdl_etag.as_deref()),
        limits.max_sdl_bytes,
        &subgraph.name,
        "SDL",
        RouterErrorKind::SchemaFetch,
    );
    let descriptor_future = async {
        match &subgraph.protocol_url {
            Some(url) => fetch_conditional(
                client,
                url,
                &subgraph.schema_headers,
                "application/json",
                previous.and_then(|input| input.descriptor_etag.as_deref()),
                limits.max_descriptor_bytes,
                &subgraph.name,
                "router descriptor",
                RouterErrorKind::AuthorizationMetadata,
            )
            .await
            .map(Some),
            None => Ok(None),
        }
    };
    let (sdl_result, descriptor_result) =
        futures::future::join(sdl_future, descriptor_future).await;
    let sdl_response = sdl_result?;
    let (sdl, sdl_etag) = match sdl_response {
        ConditionalBody::NotModified => {
            let previous = previous.ok_or_else(|| {
                RouterError::new(
                    RouterErrorKind::SchemaFetch,
                    format!(
                        "SDL endpoint for subgraph `{}` returned 304 without prior state",
                        subgraph.name
                    ),
                )
            })?;
            (
                previous.candidate.sdl.to_string(),
                previous.sdl_etag.clone(),
            )
        }
        ConditionalBody::Modified { bytes, etag } => {
            let sdl = String::from_utf8(bytes).map_err(|_| {
                RouterError::new(
                    RouterErrorKind::SchemaFetch,
                    format!("SDL for subgraph `{}` is not UTF-8", subgraph.name),
                )
            })?;
            if sdl.trim().is_empty() {
                return Err(RouterError::new(
                    RouterErrorKind::SchemaFetch,
                    format!("SDL for subgraph `{}` is empty", subgraph.name),
                ));
            }
            (sdl, etag)
        }
    };

    let (descriptor, descriptor_etag) = match descriptor_result? {
        Some(response) => match response {
            ConditionalBody::NotModified => {
                let previous = previous.ok_or_else(|| {
                    RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "router descriptor endpoint for subgraph `{}` returned 304 without prior state",
                            subgraph.name
                        ),
                    )
                })?;
                (
                    previous.descriptor.clone(),
                    previous.descriptor_etag.clone(),
                )
            }
            ConditionalBody::Modified { bytes, etag } => {
                let json = std::str::from_utf8(&bytes).map_err(|_| {
                    RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "router descriptor for subgraph `{}` is not UTF-8",
                            subgraph.name
                        ),
                    )
                })?;
                let descriptor = ValidatedSubgraphDescriptor::from_json_compatible(
                    json,
                    limits.max_extension_payload_bytes,
                )
                .map_err(|error| {
                    RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "router descriptor for subgraph `{}` is invalid: {error}",
                            subgraph.name
                        ),
                    )
                })?;
                if descriptor.descriptor().subgraph.name.as_str() != subgraph.name {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "router descriptor identity does not match configured subgraph `{}`",
                            subgraph.name
                        ),
                    ));
                }
                // A source keeps the subgraph ID it was admitted with: the
                // first fetch for a static source, or the trusted binding
                // for a dynamic one. A refresh never re-binds it.
                if let Some(admitted) = previous.and_then(|input| input.descriptor.as_ref())
                    && admitted.descriptor().subgraph.id != descriptor.descriptor().subgraph.id
                {
                    return Err(RouterError::new(
                        RouterErrorKind::AuthorizationMetadata,
                        format!(
                            "router descriptor for subgraph `{}` changed its subgraph ID; restart the router to accept a new identity",
                            subgraph.name
                        ),
                    ));
                }
                (Some(descriptor), etag)
            }
        },
        None => (None, None),
    };

    let mut candidate = CandidateSubgraph::new(&subgraph.name, &subgraph.graphql_url, &sdl);
    candidate.revision = sdl_etag.clone();
    let fingerprint = canonical_input_fingerprint(
        &sdl,
        descriptor
            .as_ref()
            .map(ValidatedSubgraphDescriptor::descriptor),
    )?;
    Ok(FetchedSubgraph {
        candidate,
        descriptor,
        sdl_etag,
        descriptor_etag,
        fingerprint,
    })
}

enum ConditionalBody {
    NotModified,
    Modified {
        bytes: Vec<u8>,
        etag: Option<String>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn fetch_conditional(
    client: &Client,
    url: &str,
    headers: &BTreeMap<String, String>,
    accept: &str,
    etag: Option<&str>,
    max_bytes: usize,
    subgraph: &str,
    resource: &str,
    kind: RouterErrorKind,
) -> Result<ConditionalBody, RouterError> {
    let mut request = client
        .get(url)
        .header("accept", accept)
        .header("user-agent", USER_AGENT);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(etag) = etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let response = fetch_bounded(
        request,
        max_bytes,
        true,
        |_| Ok(()),
        |error| {
            let detail = match error {
                FetchError::Send => format!("failed to fetch {resource} for subgraph `{subgraph}`"),
                FetchError::Status(status) => {
                    format!("{resource} endpoint for subgraph `{subgraph}` returned HTTP {status}")
                }
                FetchError::TooLarge => {
                    format!(
                        "{resource} for subgraph `{subgraph}` exceeds its configured size limit"
                    )
                }
                FetchError::Read => {
                    format!("failed while reading {resource} for subgraph `{subgraph}`")
                }
            };
            RouterError::new(kind, detail)
        },
    )
    .await?;
    if response.status == StatusCode::NOT_MODIFIED {
        return Ok(ConditionalBody::NotModified);
    }
    Ok(ConditionalBody::Modified {
        bytes: response.bytes,
        etag: response.etag,
    })
}

fn canonical_input_fingerprint(
    sdl: &str,
    descriptor: Option<&SubgraphDescriptor>,
) -> Result<String, RouterError> {
    let document = cynic_parser::parse_type_system_document(sdl).map_err(|error| {
        RouterError::new(
            RouterErrorKind::SchemaFetch,
            format!("fetched SDL is invalid: {error}"),
        )
    })?;
    let normalized_sdl = document.pretty_printer().sorted().to_string();
    let mut hasher = Sha256::new();
    write_fingerprint_part(&mut hasher, b"graphql-orm-router-input-v1");
    write_fingerprint_part(&mut hasher, normalized_sdl.as_bytes());
    if let Some(descriptor) = descriptor {
        let mut canonical = descriptor.clone();
        canonical.canonicalize();
        let metadata = serde_json::to_vec(&json!({
            "protocol_version": canonical.protocol_version,
            "subgraph": canonical.subgraph,
            "capabilities": canonical.capabilities,
            "required_semantics": canonical.required_semantics,
            "operations": canonical.operations,
            "extensions": canonical.extensions,
        }))
        .expect("canonical protocol metadata always serializes");
        write_fingerprint_part(&mut hasher, &metadata);
    }
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

fn write_fingerprint_part(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_be_bytes());
    hasher.update(bytes);
}

#[allow(clippy::too_many_arguments)]
async fn build_snapshot_async(
    inputs: Vec<FetchedSubgraph>,
    version: u64,
    authorization_required: bool,
    subscriptions_enabled: bool,
    max_extension_payload_bytes: usize,
    graph_options: GraphOptions,
    node_lookup: Option<NodeLookupConfig>,
    execution_targets: ExecutionTargets,
) -> Result<Arc<ActiveRouterGraph>, RouterError> {
    hive_router::tokio::task::spawn_blocking(move || {
        build_snapshot(
            inputs.iter().map(|input| &input.candidate),
            inputs.iter().filter_map(|input| input.descriptor.as_ref()),
            version,
            authorization_required,
            subscriptions_enabled,
            max_extension_payload_bytes,
            &graph_options,
            node_lookup.as_ref(),
            execution_targets,
        )
    })
    .await
    .map_err(|_| {
        RouterError::new(
            RouterErrorKind::Runtime,
            "candidate graph construction task failed",
        )
    })?
}

#[allow(clippy::too_many_arguments)]
fn build_snapshot<'a>(
    inputs: impl IntoIterator<Item = &'a CandidateSubgraph>,
    descriptors: impl IntoIterator<Item = &'a ValidatedSubgraphDescriptor>,
    version: u64,
    authorization_required: bool,
    subscriptions_enabled: bool,
    max_extension_payload_bytes: usize,
    graph_options: &GraphOptions,
    node_lookup: Option<&NodeLookupConfig>,
    execution_targets: ExecutionTargets,
) -> Result<Arc<ActiveRouterGraph>, RouterError> {
    graph_options.verify_manifest()?;
    let inputs = inputs.into_iter().cloned().collect::<Vec<_>>();
    let descriptors = descriptors.into_iter().cloned().collect::<Vec<_>>();
    let candidate =
        build_active_graph_with_options(&inputs, version, graph_options.hive.clone(), node_lookup);
    graph_options.verify_manifest()?;
    let graph = candidate.map_err(map_federation_error)?;
    if authorization_required && descriptors.len() != inputs.len() {
        return Err(RouterError::new(
            RouterErrorKind::AuthorizationMetadata,
            "authenticated graph requires every subgraph descriptor",
        ));
    }
    if subscriptions_enabled {
        validate_subscription_metadata(&graph, &descriptors)?;
    }
    let authorization = authorization_required
        .then(|| AuthorizationCatalog::build(&graph, &descriptors, max_extension_payload_bytes))
        .transpose()?
        .map(Arc::new);
    Ok(Arc::new(ActiveRouterGraph {
        graph,
        authorization,
        execution_targets: Arc::new(execution_targets),
    }))
}

fn validate_subscription_metadata(
    graph: &ActiveGraph,
    descriptors: &[ValidatedSubgraphDescriptor],
) -> Result<(), RouterError> {
    if graph
        .hive
        .snapshot()
        .planner
        .supergraph()
        .subscription_type
        .is_none()
    {
        return Err(RouterError::new(
            RouterErrorKind::InvalidConfiguration,
            "subscriptions are enabled but the composed graph has no subscription root",
        ));
    }
    let mut declared = false;
    for validated in descriptors {
        let descriptor = validated.descriptor();
        let owns_subscription = descriptor
            .operations
            .iter()
            .any(|operation| operation.root_type == RootOperationType::Subscription);
        if owns_subscription && !descriptor.capabilities.subscriptions {
            return Err(RouterError::new(
                RouterErrorKind::AuthorizationMetadata,
                format!(
                    "subgraph `{}` owns subscription fields without advertising subscription capability",
                    descriptor.subgraph.name.as_str()
                ),
            ));
        }
        declared |= owns_subscription;
    }
    if !declared {
        return Err(RouterError::new(
            RouterErrorKind::AuthorizationMetadata,
            "the composed subscription root has no protocol ownership declaration",
        ));
    }
    Ok(())
}

fn map_federation_error(error: FederationError) -> RouterError {
    let kind = match error {
        FederationError::Runtime { .. } => RouterErrorKind::Runtime,
        _ => RouterErrorKind::Composition,
    };
    RouterError::new(kind, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use graphql_orm_router_protocol::{
        AdvertisedEndpoint, AuthorizationRequirement, CapabilitySet, DescriptorFingerprints,
        Fingerprint, GraphqlEndpoints, OperationDescriptor, ProtocolVersion, SchemaAdvertisement,
        SubgraphId, SubgraphIdentity, SubgraphName,
    };
    use hive_router::ntex;
    use reqwest::redirect::Policy;
    use std::{
        io::{Read, Write},
        net::{SocketAddr, TcpListener, TcpStream},
        sync::{
            Mutex as StdMutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc,
        },
        thread::{self, JoinHandle},
    };

    /// Upper bound for a wait on an observable condition. It only bounds a
    /// hang; passing tests return as soon as the condition holds.
    const SETTLE_TIMEOUT: Duration = Duration::from_secs(10);

    const PRODUCT: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { product(id: ID!): Product }
        type Product @key(fields: "id") { id: ID!, name: String! }
    "#;
    const REVIEWS: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key", "@external"])
        type Product @key(fields: "id") { id: ID! @external, reviews: [Review!]! }
        type Review { body: String! }
    "#;
    const CONFLICTING_REVIEWS: &str = r#"
        extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
        type Query { review: String }
        type Product @key(fields: "id") { id: Int! }
    "#;

    #[test]
    fn canonical_input_ignores_formatting_and_advertised_endpoint_noise() {
        let first = "type Product { name: String!, id: ID! } type Query { product: Product, value: String! }";
        let second = "\n type Query { value: String! product: Product }\n type Product { id: ID! name: String! }\n";
        let first_descriptor =
            endpoint_noise_descriptor("http://old.internal/graphql", "http://old.internal/sdl");
        let second_descriptor =
            endpoint_noise_descriptor("https://new.example/graphql", "https://new.example/sdl");
        assert_eq!(
            canonical_input_fingerprint(first, Some(&first_descriptor)).unwrap(),
            canonical_input_fingerprint(second, Some(&second_descriptor)).unwrap()
        );
    }

    fn endpoint_noise_descriptor(graphql: &str, schema: &str) -> SubgraphDescriptor {
        let endpoint = |value: &str| AdvertisedEndpoint::try_from(value.to_owned()).unwrap();
        let mut descriptor = SubgraphDescriptor {
            protocol_version: ProtocolVersion { major: 1, minor: 0 },
            subgraph: SubgraphIdentity {
                id: SubgraphId::try_from("products-service".to_owned()).unwrap(),
                name: SubgraphName::try_from("products".to_owned()).unwrap(),
            },
            graphql: GraphqlEndpoints {
                http: endpoint(graphql),
                websocket: None,
            },
            schema: SchemaAdvertisement {
                url: endpoint(schema),
            },
            capabilities: CapabilitySet {
                subscriptions: false,
                authorization_metadata: true,
                schema_fingerprints: true,
            },
            required_semantics: vec!["authorizationMetadata".to_owned()],
            operations: vec![OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "value".to_owned(),
                arguments: Vec::new(),
                authorization: AuthorizationRequirement::Public,
            }],
            extensions: Vec::new(),
            fingerprints: DescriptorFingerprints {
                schema: Fingerprint::sha256("schema"),
                authorization: Fingerprint::sha256("authorization"),
                combined: Fingerprint::sha256("combined"),
            },
        };
        descriptor.fingerprints.authorization = descriptor.authorization_fingerprint();
        descriptor.fingerprints.combined = descriptor.combined_fingerprint();
        descriptor
    }

    #[ntex::test]
    async fn refreshed_descriptor_keeps_the_admitted_subgraph_id() {
        let sdl = MutableEndpoint::new("type Query { value: String! }", "sdl-1");
        let admitted =
            endpoint_noise_descriptor("http://old.internal/graphql", "http://old.internal/sdl");
        let protocol = MutableEndpoint::new(&serde_json::to_string(&admitted).unwrap(), "d-1");
        let config = StaticSubgraph::new("products", "http://products.test/graphql", sdl.url())
            .with_protocol_url(protocol.url());
        let client = Client::builder().no_proxy().build().unwrap();
        let initial = fetch_initial(&client, &config, test_fetch_limits())
            .await
            .unwrap();

        // A changed descriptor with the same identity refreshes normally.
        let mut same_identity =
            endpoint_noise_descriptor("https://new.example/graphql", "https://new.example/sdl");
        same_identity.fingerprints.combined = same_identity.combined_fingerprint();
        protocol.set(&serde_json::to_string(&same_identity).unwrap(), "d-2", 200);
        let refreshed = fetch_refresh(&client, &config, &initial, test_fetch_limits())
            .await
            .unwrap();
        assert_eq!(
            refreshed
                .descriptor
                .as_ref()
                .unwrap()
                .descriptor()
                .subgraph
                .id
                .as_str(),
            "products-service"
        );

        let mut moved = admitted.clone();
        moved.subgraph.id = SubgraphId::try_from("other-service".to_owned()).unwrap();
        moved.fingerprints.authorization = moved.authorization_fingerprint();
        moved.fingerprints.combined = moved.combined_fingerprint();
        protocol.set(&serde_json::to_string(&moved).unwrap(), "d-3", 200);
        let Err(error) = fetch_refresh(&client, &config, &refreshed, test_fetch_limits()).await
        else {
            panic!("a refresh must not re-bind the subgraph ID");
        };
        assert_eq!(error.kind(), RouterErrorKind::AuthorizationMetadata);
        assert!(
            error.to_string().contains("changed its subgraph ID"),
            "{error}"
        );

        // A fresh admission, as after a restart, accepts the new identity.
        let restarted = fetch_initial(&client, &config, test_fetch_limits())
            .await
            .unwrap();
        assert_eq!(
            restarted
                .descriptor
                .as_ref()
                .unwrap()
                .descriptor()
                .subgraph
                .id
                .as_str(),
            "other-service"
        );
    }

    #[ntex::test]
    async fn prefetch_registration_states_are_safe_and_process_local() {
        let endpoint = MutableEndpoint::new("type Query { value: String! }", "v1");
        let config = StaticSubgraph::new("values", "http://values.test/graphql", endpoint.url());
        let lifecycle = lifecycle(&[config], 1).await;

        lifecycle
            .record_registration("reviews", "reviews-service")
            .await;
        let registered = lifecycle.status().await;
        let registration = registered
            .subgraphs()
            .iter()
            .find(|status| status.name() == "reviews")
            .unwrap();
        assert_eq!(registration.id(), Some("reviews-service"));
        assert_eq!(registration.source_kind(), SubgraphSourceKind::Dynamic);
        assert_eq!(registration.state(), SubgraphRuntimeState::Registered);
        assert!(!registration.is_active());

        lifecycle
            .record_registration_candidate("reviews", "reviews-service")
            .await;
        assert_eq!(
            lifecycle
                .status()
                .await
                .subgraphs()
                .iter()
                .find(|status| status.name() == "reviews")
                .unwrap()
                .state(),
            SubgraphRuntimeState::Candidate
        );

        lifecycle
            .record_registration_rejected(
                "reviews",
                "reviews-service",
                &RouterError::new(RouterErrorKind::Registration, "safe admission failure"),
            )
            .await;
        let rejected = lifecycle.status().await;
        let registration = rejected
            .subgraphs()
            .iter()
            .find(|status| status.name() == "reviews")
            .unwrap();
        assert_eq!(registration.state(), SubgraphRuntimeState::Rejected);
        assert_eq!(registration.last_error(), Some("safe admission failure"));
        assert!(registration.active_fingerprint().is_none());
    }

    #[ntex::test]
    async fn conditional_refresh_activation_health_and_failed_removal_preserve_lkg() {
        let endpoint = MutableEndpoint::new("type Query { value: String! }", "v1");
        let config = StaticSubgraph::new("values", "http://values.test/graphql", endpoint.url());
        let lifecycle = lifecycle(&[config], 1).await;
        let handle = RouterHandle::new(lifecycle.clone());
        let initial = handle.status().await.active_graph().clone();

        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        assert_eq!(handle.status().await.active_graph(), &initial);
        assert!(endpoint.conditional_requests() >= 1);

        endpoint.set("type Query { value: String!, version: Int! }", "v2", 200);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Activated
        );
        let activated = handle.status().await;
        assert_eq!(activated.active_graph().version(), 2);
        assert_ne!(
            activated.active_graph().fingerprint(),
            initial.fingerprint()
        );

        endpoint.set("type Query { broken: }", "v3", 200);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        let unhealthy = handle.status().await;
        assert_eq!(unhealthy.active_graph(), activated.active_graph());
        assert_eq!(
            unhealthy.subgraphs()[0].state(),
            SubgraphRuntimeState::Unhealthy
        );
        assert!(unhealthy.subgraphs()[0].last_error().is_some());

        endpoint.set(
            "\n type Query { value: String! version: Int! }\n",
            "v4",
            200,
        );
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        assert_eq!(
            handle.status().await.subgraphs()[0].state(),
            SubgraphRuntimeState::Active
        );

        assert!(handle.remove_subgraph("values").await.is_err());
        assert_eq!(
            handle.status().await.active_graph(),
            activated.active_graph()
        );
    }

    #[ntex::test]
    async fn refresh_retries_are_bounded_and_preserve_the_executable_graph() {
        let endpoint = MutableEndpoint::new("type Query { value: String! }", "v1");
        let config = StaticSubgraph::new("values", "http://values.test/graphql", endpoint.url());
        let lifecycle = lifecycle(&[config], 3).await;
        let handle = RouterHandle::new(lifecycle);
        let initial = handle.status().await.active_graph().clone();
        let before = endpoint.requests();

        endpoint.set("", "unavailable", 503);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        assert_eq!(endpoint.requests() - before, 3);
        let status = handle.status().await;
        assert_eq!(status.active_graph(), &initial);
        assert_eq!(
            status.subgraphs()[0].state(),
            SubgraphRuntimeState::Unhealthy
        );
    }

    #[ntex::test]
    async fn incompatible_candidate_and_explicit_removal_are_atomic() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let reviews = MutableEndpoint::new(REVIEWS, "reviews-v1");
        let configs = [
            StaticSubgraph::new("products", "http://products.test/graphql", products.url()),
            StaticSubgraph::new("reviews", "http://reviews.test/graphql", reviews.url()),
        ];
        let lifecycle = lifecycle(&configs, 1).await;
        let handle = RouterHandle::new(lifecycle);
        let initial = handle.status().await.active_graph().clone();

        reviews.set(CONFLICTING_REVIEWS, "reviews-v2", 200);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Rejected
        );
        let rejected = handle.status().await;
        assert_eq!(rejected.active_graph(), &initial);
        let review_status = rejected
            .subgraphs()
            .iter()
            .find(|status| status.name() == "reviews")
            .unwrap();
        assert_eq!(review_status.state(), SubgraphRuntimeState::Rejected);
        assert!(review_status.is_active());
        assert!(review_status.observed_fingerprint().is_some());

        let rejected_identity = rejected.active_graph().clone();
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged,
            "an unchanged rejected ETag must not be recomposed"
        );
        let still_rejected = handle.status().await;
        assert_eq!(still_rejected.active_graph(), &rejected_identity);
        assert_eq!(
            still_rejected
                .subgraphs()
                .iter()
                .find(|status| status.name() == "reviews")
                .unwrap()
                .state(),
            SubgraphRuntimeState::Rejected
        );

        reviews.set(REVIEWS, "reviews-v3", 200);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        let removed = handle.remove_subgraph("reviews").await.unwrap();
        assert_eq!(removed.version(), 2);
        let status = handle.status().await;
        let review_status = status
            .subgraphs()
            .iter()
            .find(|status| status.name() == "reviews")
            .unwrap();
        assert_eq!(review_status.state(), SubgraphRuntimeState::Disabled);
        assert!(!review_status.is_active());

        assert!(handle.remove_subgraph("products").await.is_err());
        assert_eq!(handle.status().await.active_graph(), &removed);
    }

    #[ntex::test]
    async fn dynamic_only_removal_refuses_static_subgraphs_and_preserves_the_graph() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let reviews = MutableEndpoint::new(REVIEWS, "reviews-v1");
        let configs = [
            StaticSubgraph::new("products", "http://products.test/graphql", products.url()),
            StaticSubgraph::new("reviews", "http://reviews.test/graphql", reviews.url()),
        ];
        let lifecycle = lifecycle(&configs, 1).await;
        let initial = lifecycle.status().await.active_graph().clone();

        let error = lifecycle
            .remove_dynamic_subgraph("reviews")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("static subgraph"), "{error}");
        let status = lifecycle.status().await;
        assert_eq!(status.active_graph(), &initial);
        assert!(status.subgraphs().iter().all(SubgraphStatus::is_active));
        assert!(lifecycle.remove_dynamic_subgraph("missing").await.is_err());

        // The hosting process keeps its in-process removal of static sources.
        assert_eq!(
            lifecycle
                .remove_subgraph("reviews")
                .await
                .unwrap()
                .version(),
            2
        );
    }

    #[ntex::test]
    async fn bounded_repeated_reload_campaign_retains_health_and_monotonic_identity() {
        const RELOADS: u64 = 24;
        let endpoint = MutableEndpoint::new("type Query { value: String! }", "generation-1");
        let config = StaticSubgraph::new("values", "http://values.test/graphql", endpoint.url());
        let lifecycle = lifecycle(&[config], 2).await;
        let handle = RouterHandle::new(lifecycle);

        for generation in 2..=RELOADS + 1 {
            endpoint.set(
                &format!("type Query {{ value: String!, generation{generation}: String }}"),
                &format!("generation-{generation}"),
                200,
            );
            assert_eq!(
                handle.refresh().await.unwrap(),
                SchemaRefreshOutcome::Activated
            );
            assert_eq!(handle.status().await.active_graph().version(), generation);
        }

        let active = handle.status().await.active_graph().clone();
        endpoint.set("", "bounded-outage", 503);
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Unchanged
        );
        assert_eq!(handle.status().await.active_graph(), &active);
        assert_eq!(
            handle.status().await.subgraphs()[0].state(),
            SubgraphRuntimeState::Unhealthy
        );

        endpoint.set(
            "type Query { value: String!, recovered: String }",
            "recovered",
            200,
        );
        assert_eq!(
            handle.refresh().await.unwrap(),
            SchemaRefreshOutcome::Activated
        );
        let recovered = handle.status().await;
        assert_eq!(recovered.active_graph().version(), RELOADS + 2);
        assert_eq!(
            recovered.subgraphs()[0].state(),
            SubgraphRuntimeState::Active
        );
        let metrics = handle.metrics();
        assert_eq!(metrics.active_graph_version(), RELOADS + 2);
        assert_eq!(metrics.schema_refresh_total(), RELOADS + 2);
        assert_eq!(metrics.composition_failure_total(), 0);
    }

    #[ntex::test]
    async fn cancelled_and_serialized_refreshes_cannot_publish_an_older_candidate() {
        let endpoint = MutableEndpoint::new("type Query { one: String }", "v1");
        let config = StaticSubgraph::new("values", "http://values.test/graphql", endpoint.url());
        let lifecycle = lifecycle(&[config], 1).await;
        let handle = RouterHandle::new(lifecycle.clone());

        // Cancel the refresh exactly while its SDL fetch is held in flight.
        endpoint.hold_next_response();
        endpoint.set("type Query { one: String, cancelled: String }", "v2", 200);
        let request_target = endpoint.requests() + 1;
        match futures::future::select(
            Box::pin(handle.refresh()),
            Box::pin(endpoint.wait_for_requests(request_target)),
        )
        .await
        {
            futures::future::Either::Left(_) => panic!("the held refresh must not complete"),
            futures::future::Either::Right(((), refresh)) => drop(refresh),
        }
        endpoint.release_held_response();
        assert_eq!(handle.status().await.active_graph().version(), 1);

        endpoint.set("type Query { one: String, two: String }", "v3", 200);
        // Kept on purpose: the second refresh queues behind this one without a
        // visible signal. Without serialisation it would publish v4 inside this
        // window and the slower v3 answer would then overwrite it.
        endpoint.set_delay(Duration::from_millis(150));
        let request_target = endpoint.requests() + 1;
        let (tx, rx) = futures::channel::oneshot::channel();
        let first = handle.clone();
        hive_router::ntex::rt::spawn(async move {
            // A cancelled fixture receiver no longer observes the refresh.
            let _ = tx.send(first.refresh().await);
        });
        endpoint.wait_for_requests(request_target).await;
        endpoint.set("type Query { one: String, three: String }", "v4", 200);
        endpoint.set_delay(Duration::ZERO);
        let second = handle.refresh().await.unwrap();
        assert_eq!(rx.await.unwrap().unwrap(), SchemaRefreshOutcome::Activated);
        assert_eq!(second, SchemaRefreshOutcome::Activated);
        let active = lifecycle.load();
        assert_eq!(active.graph.version, 3);
        assert!(active.graph.supergraph_sdl.contains("three"));
        assert!(!active.graph.supergraph_sdl.contains("two"));
    }

    #[ntex::test]
    async fn slow_schema_refresh_does_not_block_status_execution_or_removal() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let reviews = MutableEndpoint::new(REVIEWS, "reviews-v1");
        let configs = [
            StaticSubgraph::new("products", "http://products.test/graphql", products.url()),
            StaticSubgraph::new("reviews", "http://reviews.test/graphql", reviews.url()),
        ];
        let lifecycle = lifecycle(&configs, 1).await;
        let handle = RouterHandle::new(lifecycle.clone());

        // A changed but slow SDL endpoint keeps one refresh round in flight.
        reviews.set(
            &REVIEWS.replace("body: String!", "body: String!, stars: Int"),
            "reviews-v2",
            200,
        );
        reviews.hold_next_response();
        let request_target = reviews.requests() + 1;
        let (tx, rx) = futures::channel::oneshot::channel();
        let refreshing = handle.clone();
        hive_router::ntex::rt::spawn(async move {
            // A cancelled fixture receiver no longer observes the refresh.
            let _ = tx.send(refreshing.refresh().await);
        });
        reviews.wait_for_requests(request_target).await;

        // The SDL fetch is held until released below, so these bounds only
        // turn a blocked call into a failure instead of a hang.
        let bound = SETTLE_TIMEOUT;
        hive_router::tokio::time::timeout(bound, handle.status())
            .await
            .expect("status must not wait for schema-refresh network I/O");
        hive_router::tokio::time::timeout(
            bound,
            lifecycle.validate_execution_target("products", "http://products.test/graphql"),
        )
        .await
        .expect("subgraph execution must not wait for schema-refresh network I/O")
        .unwrap();
        let removed = hive_router::tokio::time::timeout(bound, handle.remove_subgraph("reviews"))
            .await
            .expect("removal must not wait for schema-refresh network I/O")
            .unwrap();
        assert_eq!(removed.version(), 2);

        // The in-flight round observed `reviews` before its removal and must
        // not resurrect it or publish over the removal.
        reviews.release_held_response();
        assert_eq!(rx.await.unwrap().unwrap(), SchemaRefreshOutcome::Unchanged);
        let status = handle.status().await;
        assert_eq!(status.active_graph(), &removed);
        let review_status = status
            .subgraphs()
            .iter()
            .find(|status| status.name() == "reviews")
            .unwrap();
        assert_eq!(review_status.state(), SubgraphRuntimeState::Disabled);
        assert!(!review_status.is_active());
        assert!(!lifecycle.load().graph.supergraph_sdl.contains("stars"));
    }

    #[ntex::test]
    async fn failed_dynamic_registration_does_not_overwrite_execution_targets() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let configs = [StaticSubgraph::new(
            "products",
            "http://products.test/graphql",
            products.url(),
        )];
        let lifecycle = lifecycle(&configs, 1).await;

        let make_dynamic = |graphql_url: &str, sdl: &str| {
            let config = StaticSubgraph::new("reviews", graphql_url, "http://127.0.0.1:41000/sdl");
            let descriptor = ValidatedSubgraphDescriptor::validate(
                graphql_orm_router_protocol::SubgraphDescriptorBuilder::new(
                    "reviews-service",
                    "reviews",
                    graphql_url,
                    "http://127.0.0.1:41000/sdl",
                    Fingerprint::sha256(sdl),
                )
                .unwrap()
                .build()
                .unwrap(),
                graphql_orm_router_protocol::DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
            )
            .unwrap();
            let fetched = FetchedSubgraph::from_dynamic_parts(
                &config,
                sdl.to_owned(),
                descriptor,
                None,
                None,
            )
            .unwrap();
            let policy = NetworkPolicy::new()
                .allow_host("127.0.0.1")
                .allow_port(41001)
                .allow_port(41002)
                .allow_network("127.0.0.0/8".parse().unwrap())
                .allow_loopback(true);
            let client = Client::builder().no_proxy().build().unwrap();
            (config, fetched, client, policy)
        };

        let endpoint_v1 = "http://127.0.0.1:41001/graphql";
        let (cfg1, fetched1, client1, policy1) = make_dynamic(endpoint_v1, REVIEWS);
        lifecycle
            .register_dynamic(cfg1, fetched1, client1, policy1)
            .await
            .expect("initial dynamic registration succeeds");
        let pinned_v2 = lifecycle.load();
        pinned_v2
            .execution_targets
            .validate("reviews", endpoint_v1)
            .await
            .expect("active dynamic endpoint validates on pinned graph");

        // Remove `reviews`, then attempt a failed dynamic registration at a
        // new endpoint (composition fails because Product key is incompatible).
        lifecycle.remove_dynamic_subgraph("reviews").await.unwrap();
        let endpoint_bad = "http://127.0.0.1:41002/graphql";
        let bad_sdl = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
            type Product @key(fields: "missingField") { id: ID! }
        "#;
        let (cfg_bad, fetched_bad, client_bad, policy_bad) = make_dynamic(endpoint_bad, bad_sdl);
        let err = lifecycle
            .register_dynamic(cfg_bad, fetched_bad, client_bad, policy_bad)
            .await
            .expect_err("incompatible dynamic SDL must fail composition");
        assert_eq!(err.kind(), RouterErrorKind::Composition);

        // The rejected candidate's endpoint must NOT be admitted into
        // execution_targets, and the pinned prior graph remains intact.
        assert!(
            lifecycle
                .validate_execution_target("reviews", endpoint_bad)
                .await
                .is_err(),
            "failed dynamic registration must not admit its endpoint into execution_targets"
        );
        pinned_v2
            .execution_targets
            .validate("reviews", endpoint_v1)
            .await
            .expect("in-flight graph pinned to v2 must keep validating endpoint_v1");

        // Re-registering `reviews` at a new valid endpoint publishes a new
        // graph without breaking in-flight requests pinned to v2.
        let (cfg2, fetched2, client2, policy2) = make_dynamic(endpoint_bad, REVIEWS);
        lifecycle
            .register_dynamic(cfg2, fetched2, client2, policy2)
            .await
            .expect("valid dynamic re-registration succeeds");
        let pinned_v4 = lifecycle.load();
        pinned_v4
            .execution_targets
            .validate("reviews", endpoint_bad)
            .await
            .expect("new graph validates new dynamic endpoint");
        assert!(
            pinned_v4
                .execution_targets
                .validate("reviews", endpoint_v1)
                .await
                .is_err(),
            "new graph must reject superseded dynamic endpoint"
        );
        pinned_v2
            .execution_targets
            .validate("reviews", endpoint_v1)
            .await
            .expect(
                "in-flight graph pinned to v2 must keep validating endpoint_v1 after hot reload",
            );
        assert!(
            pinned_v2
                .execution_targets
                .validate("reviews", endpoint_bad)
                .await
                .is_err(),
            "in-flight graph pinned to v2 must not accept the later endpoint"
        );
    }

    #[ntex::test]
    async fn admission_attempts_are_bounded_and_evict_oldest_rejected_entries() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let configs = [StaticSubgraph::new(
            "products",
            "http://products.test/graphql",
            products.url(),
        )];
        let lifecycle = lifecycle(&configs, 1).await;
        let error = RouterError::new(RouterErrorKind::Registration, "rejected in test");

        // Record one in-progress candidate plus 300 distinct rejected names.
        lifecycle
            .record_registration_candidate("active-candidate", "active-candidate-id")
            .await;
        for index in 0..300_usize {
            lifecycle
                .record_registration_rejected(
                    &format!("rejected-{index:03}"),
                    &format!("rejected-id-{index:03}"),
                    &error,
                )
                .await;
        }

        let status = lifecycle.status().await;
        // 1 static source (`products`) + at most 256 admission attempts.
        assert!(
            status.subgraphs().len() <= 1 + 256,
            "admission_attempts must stay bounded, got {} total subgraphs",
            status.subgraphs().len()
        );
        let names = status
            .subgraphs()
            .iter()
            .map(SubgraphStatus::name)
            .collect::<std::collections::BTreeSet<_>>();
        assert!(
            names.contains("active-candidate"),
            "in-progress candidate attempt should be retained over old rejected entries"
        );
        assert!(
            names.contains("rejected-299"),
            "most recent rejected attempt should be retained"
        );
        assert!(
            !names.contains("rejected-000"),
            "oldest rejected attempt should have been evicted"
        );
    }

    #[ntex::test]
    async fn router_decodes_max_depth_extension_payload_over_the_wire() {
        let mut payload = serde_json::Value::Bool(true);
        for _ in 0..124_usize {
            let mut map = serde_json::Map::new();
            map.insert("n".to_owned(), payload);
            payload = serde_json::Value::Object(map);
        }
        let extension =
            graphql_orm_router_protocol::DescriptorExtension::new("max-depth", 1, payload)
                .expect("depth 124 extension must pass protocol validation");
        let sdl_endpoint = MutableEndpoint::new(PRODUCT, "products-v1");
        let descriptor = graphql_orm_router_protocol::SubgraphDescriptorBuilder::new(
            "products-service",
            "products",
            "http://products.test/graphql",
            sdl_endpoint.url(),
            Fingerprint::sha256(PRODUCT),
        )
        .unwrap()
        .extension(extension)
        .build()
        .expect("descriptor with depth 124 extension must build");
        let protocol_endpoint =
            MutableEndpoint::new(&serde_json::to_string(&descriptor).unwrap(), "d-1");
        let config = StaticSubgraph::new(
            "products",
            "http://products.test/graphql",
            sdl_endpoint.url(),
        )
        .with_protocol_url(protocol_endpoint.url());
        let client = Client::builder().no_proxy().build().unwrap();
        let fetched = fetch_initial(&client, &config, test_fetch_limits())
            .await
            .expect("router must decode depth 124 extension payload over the wire");
        assert_eq!(
            fetched
                .descriptor
                .as_ref()
                .unwrap()
                .descriptor()
                .extensions
                .len(),
            1,
            "decoded descriptor must retain the depth 124 extension"
        );
    }

    #[ntex::test]
    async fn router_enforces_and_respects_bounded_extension_payload_limits() {
        let sdl_endpoint = MutableEndpoint::new("type Query { ok: Boolean }", "sdl-1");
        let large_value = "a".repeat(1_200_000);
        let extension =
            graphql_orm_router_protocol::DescriptorExtension::new_with_max_payload_bytes(
                "large-extension",
                1,
                serde_json::json!({ "data": large_value }),
                2 * 1024 * 1024,
            )
            .expect("payload within 2 MiB explicit limit validates");
        let descriptor = graphql_orm_router_protocol::SubgraphDescriptorBuilder::new(
            "products-service",
            "products",
            "http://products.test/graphql",
            sdl_endpoint.url(),
            graphql_orm_router_protocol::Fingerprint::sha256("type Query { ok: Boolean }"),
        )
        .unwrap()
        .max_extension_payload_bytes(2 * 1024 * 1024)
        .extension(extension)
        .build()
        .unwrap();
        let protocol_endpoint =
            MutableEndpoint::new(&serde_json::to_string(&descriptor).unwrap(), "d-1");
        let config = StaticSubgraph::new(
            "products",
            "http://products.test/graphql",
            sdl_endpoint.url(),
        )
        .with_protocol_url(protocol_endpoint.url());
        let client = Client::builder().no_proxy().build().unwrap();

        // Default 1 MiB extension payload cap still rejects the >1 MiB payload.
        let Err(rejected) = fetch_initial(&client, &config, test_fetch_limits()).await else {
            panic!("default 1 MiB extension limit must refuse oversized payload");
        };
        assert_eq!(rejected.kind(), RouterErrorKind::AuthorizationMetadata);

        // Raising the bounded descriptor and extension caps admits it.
        let raised = FetchLimits {
            max_sdl_bytes: 1024 * 1024,
            max_descriptor_bytes: 4 * 1024 * 1024,
            max_extension_payload_bytes: 2 * 1024 * 1024,
        };
        let fetched = fetch_initial(&client, &config, raised)
            .await
            .expect("raised bounded limits must admit the extension");
        assert_eq!(
            fetched
                .descriptor
                .as_ref()
                .unwrap()
                .descriptor()
                .extensions
                .len(),
            1
        );
    }

    #[ntex::test]
    async fn authenticated_graph_publication_uses_configured_extension_payload_limit() {
        const RAISED_EXTENSION_CAP: usize = 2 * 1024 * 1024;
        const RAISED_DESCRIPTOR_CAP: usize = 4 * 1024 * 1024;

        let products_sdl_v1 = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
            type Query { productOk: Boolean! }
        "#;
        let products_sdl_v2 = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
            type Query { productOk: Boolean!, productCount: Int! }
        "#;
        let reviews_sdl = r#"
            extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
            type Query { reviewOk: Boolean! }
        "#;

        let build_descriptor = |service: &str,
                                name: &str,
                                graphql_url: &str,
                                sdl_url: &str,
                                sdl: &str,
                                fields: &[&str],
                                fill_byte: &str| {
            let extension =
                graphql_orm_router_protocol::DescriptorExtension::new_with_max_payload_bytes(
                    "large-extension",
                    1,
                    serde_json::json!({ "data": fill_byte.repeat(1_200_000) }),
                    RAISED_EXTENSION_CAP,
                )
                .expect("payload within raised 2 MiB limit validates");
            let mut builder = graphql_orm_router_protocol::SubgraphDescriptorBuilder::new(
                service,
                name,
                graphql_url,
                sdl_url,
                Fingerprint::sha256(sdl),
            )
            .unwrap()
            .capabilities(CapabilitySet {
                authorization_metadata: true,
                schema_fingerprints: true,
                ..CapabilitySet::default()
            })
            .require_semantic("authorizationMetadata")
            .max_extension_payload_bytes(RAISED_EXTENSION_CAP)
            .extension(extension);
            for field in fields {
                builder = builder.operation(OperationDescriptor {
                    root_type: RootOperationType::Query,
                    field_name: (*field).to_owned(),
                    arguments: Vec::new(),
                    authorization: AuthorizationRequirement::Authenticated,
                });
            }
            builder.build().unwrap()
        };

        let products_sdl = MutableEndpoint::new(products_sdl_v1, "p-sdl-1");
        let products_desc_v1 = build_descriptor(
            "products-service",
            "products",
            "http://127.0.0.1:42001/graphql",
            &products_sdl.url(),
            products_sdl_v1,
            &["productOk"],
            "a",
        );
        let products_protocol =
            MutableEndpoint::new(&serde_json::to_string(&products_desc_v1).unwrap(), "p-d-1");
        let products_config = StaticSubgraph::new(
            "products",
            "http://127.0.0.1:42001/graphql",
            products_sdl.url(),
        )
        .with_protocol_url(products_protocol.url());

        // 1. Authenticated RouterConfig::prepare() with raised limits must
        //    publish the initial candidate graph with a >1 MiB extension.
        #[derive(Debug)]
        struct TestAuth;
        impl crate::AuthenticationProvider for TestAuth {
            fn authenticate_bearer(
                &self,
                _token: &str,
            ) -> Result<crate::AuthenticatedPrincipal, crate::AuthenticationError> {
                crate::AuthenticatedPrincipal::new("caller", ["read"], None)
            }
        }
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap();
        let prepared = crate::RouterConfig::new(listener)
            .with_authentication_provider(Arc::new(TestAuth))
            .with_max_descriptor_bytes(RAISED_DESCRIPTOR_CAP)
            .with_max_extension_payload_bytes(RAISED_EXTENSION_CAP)
            .with_subgraph(products_config.clone())
            .prepare()
            .await
            .expect("authenticated RouterConfig::prepare must admit >1 MiB extension under raised limit");
        drop(prepared);

        // 2. Authenticated GraphLifecycle: initial publication, polling
        //    refresh, dynamic registration, and replacement snapshot removal
        //    must all preserve the raised max_extension_payload_bytes limit.
        let raised = FetchLimits {
            max_sdl_bytes: 1024 * 1024,
            max_descriptor_bytes: RAISED_DESCRIPTOR_CAP,
            max_extension_payload_bytes: RAISED_EXTENSION_CAP,
        };
        let client = Client::builder().no_proxy().build().unwrap();
        let initial = fetch_initial(&client, &products_config, raised)
            .await
            .expect("static fetch succeeds under raised limit");
        let lifecycle = GraphLifecycle::new(
            std::slice::from_ref(&products_config),
            vec![initial],
            client.clone(),
            raised,
            1,
            Duration::from_millis(10),
            Duration::from_secs(60),
            true,
            false,
            GraphOptions::default(),
            None,
        )
        .expect("authenticated static graph publication succeeds above 1 MiB");
        assert_eq!(lifecycle.load().graph.version, 1);
        assert!(lifecycle.load().authorization.is_some());

        // Polling refresh with a new >1 MiB extension payload.
        let products_desc_v2 = build_descriptor(
            "products-service",
            "products",
            "http://127.0.0.1:42001/graphql",
            &products_sdl.url(),
            products_sdl_v2,
            &["productOk", "productCount"],
            "b",
        );
        products_sdl.set(products_sdl_v2, "p-sdl-2", 200);
        products_protocol.set(
            &serde_json::to_string(&products_desc_v2).unwrap(),
            "p-d-2",
            200,
        );
        assert_eq!(
            lifecycle
                .refresh()
                .await
                .expect("authenticated refresh succeeds"),
            SchemaRefreshOutcome::Activated
        );
        assert_eq!(lifecycle.load().graph.version, 2);

        // Dynamic registration with its own >1 MiB extension payload.
        let reviews_desc = build_descriptor(
            "reviews-service",
            "reviews",
            "http://127.0.0.1:42002/graphql",
            "http://127.0.0.1:42002/sdl",
            reviews_sdl,
            &["reviewOk"],
            "c",
        );
        let reviews_json = serde_json::to_string(&reviews_desc).unwrap();
        let validated_reviews =
            ValidatedSubgraphDescriptor::from_json_compatible(&reviews_json, RAISED_EXTENSION_CAP)
                .expect("dynamic descriptor validates under raised limit");
        let reviews_config = StaticSubgraph::new(
            "reviews",
            "http://127.0.0.1:42002/graphql",
            "http://127.0.0.1:42002/sdl",
        );
        let reviews_fetched = FetchedSubgraph::from_dynamic_parts(
            &reviews_config,
            reviews_sdl.to_owned(),
            validated_reviews,
            None,
            None,
        )
        .unwrap();
        let policy = NetworkPolicy::new()
            .allow_host("127.0.0.1")
            .allow_port(42002)
            .allow_network("127.0.0.0/8".parse().unwrap())
            .allow_loopback(true);
        let registered = lifecycle
            .register_dynamic(reviews_config, reviews_fetched, client, policy)
            .await
            .expect("authenticated dynamic publication succeeds above 1 MiB");
        assert_eq!(registered.version(), 3);

        // Replacement snapshot when removing the dynamic subgraph while the
        // remaining static subgraph still carries a >1 MiB extension payload.
        let replaced = lifecycle
            .remove_dynamic_subgraph("reviews")
            .await
            .expect("authenticated replacement snapshot succeeds above 1 MiB");
        assert_eq!(replaced.version(), 4);
    }

    fn test_fetch_limits() -> FetchLimits {
        FetchLimits {
            max_sdl_bytes: 1024 * 1024,
            max_descriptor_bytes: 2 * 1024 * 1024,
            max_extension_payload_bytes:
                graphql_orm_router_protocol::DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        }
    }

    async fn lifecycle(configs: &[StaticSubgraph], attempts: usize) -> Arc<GraphLifecycle> {
        let client = Client::builder()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let limits = test_fetch_limits();
        let fetched = futures::future::try_join_all(
            configs
                .iter()
                .map(|config| fetch_initial(&client, config, limits)),
        )
        .await
        .unwrap();
        GraphLifecycle::new(
            configs,
            fetched,
            client,
            limits,
            attempts,
            Duration::ZERO,
            Duration::from_secs(60),
            false,
            false,
            GraphOptions::default(),
            None,
        )
        .unwrap()
    }

    struct MutableEndpoint {
        address: SocketAddr,
        state: Arc<StdMutex<EndpointState>>,
        requests: Arc<AtomicUsize>,
        conditional_requests: Arc<AtomicUsize>,
        /// Holds only the next request's response until released or dropped.
        hold_next: Arc<StdMutex<Option<mpsc::Receiver<()>>>>,
        release_held: StdMutex<Option<mpsc::Sender<()>>>,
        stopping: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    #[derive(Clone)]
    struct EndpointState {
        body: String,
        etag: String,
        status: u16,
        delay: Duration,
    }

    impl MutableEndpoint {
        fn new(body: &str, etag: &str) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let address = listener.local_addr().unwrap();
            let state = Arc::new(StdMutex::new(EndpointState {
                body: body.to_owned(),
                etag: etag.to_owned(),
                status: 200,
                delay: Duration::ZERO,
            }));
            let requests = Arc::new(AtomicUsize::new(0));
            let conditional_requests = Arc::new(AtomicUsize::new(0));
            let hold_next = Arc::new(StdMutex::new(None::<mpsc::Receiver<()>>));
            let stopping = Arc::new(AtomicBool::new(false));
            let thread_state = state.clone();
            let thread_requests = requests.clone();
            let thread_conditional = conditional_requests.clone();
            let thread_hold = hold_next.clone();
            let thread_stopping = stopping.clone();
            let thread = thread::spawn(move || {
                // Blocking accept; `Drop` sets `stopping` and connects to wake it.
                while let Ok((stream, _)) = listener.accept() {
                    if thread_stopping.load(Ordering::Acquire) {
                        return;
                    }
                    let state = thread_state.clone();
                    let requests = thread_requests.clone();
                    let conditional = thread_conditional.clone();
                    let hold = thread_hold.clone();
                    thread::spawn(move || {
                        // The client may leave before the fixture can write its response.
                        let _ = serve_endpoint(stream, state, requests, conditional, hold);
                    });
                }
            });
            Self {
                address,
                state,
                requests,
                conditional_requests,
                hold_next,
                release_held: StdMutex::new(None),
                stopping,
                thread: Some(thread),
            }
        }

        fn url(&self) -> String {
            format!("http://{}/sdl", self.address)
        }

        fn set(&self, body: &str, etag: &str, status: u16) {
            let mut state = self.state.lock().unwrap();
            state.body = body.to_owned();
            state.etag = etag.to_owned();
            state.status = status;
        }

        fn set_delay(&self, delay: Duration) {
            self.state.lock().unwrap().delay = delay;
        }

        /// Holds the next request's response until [`Self::release_held_response`]
        /// or until the endpoint drops.
        fn hold_next_response(&self) {
            let (release, hold) = mpsc::channel();
            *self.hold_next.lock().unwrap() = Some(hold);
            *self.release_held.lock().unwrap() = Some(release);
        }

        fn release_held_response(&self) {
            drop(self.release_held.lock().unwrap().take());
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::Acquire)
        }

        fn conditional_requests(&self) -> usize {
            self.conditional_requests.load(Ordering::Acquire)
        }

        async fn wait_for_requests(&self, target: usize) {
            let deadline = std::time::Instant::now() + SETTLE_TIMEOUT;
            while self.requests() < target {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for SDL request {target}"
                );
                hive_router::tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }
    }

    impl Drop for MutableEndpoint {
        fn drop(&mut self) {
            self.stopping.store(true, Ordering::Release);
            self.release_held_response();
            // Wake the blocking listener so it observes `stopping`.
            let _ = TcpStream::connect(self.address);
            if let Some(thread) = self.thread.take() {
                // Join the fixture worker during best-effort teardown.
                let _ = thread.join();
            }
        }
    }

    fn serve_endpoint(
        mut stream: std::net::TcpStream,
        state: Arc<StdMutex<EndpointState>>,
        requests: Arc<AtomicUsize>,
        conditional_requests: Arc<AtomicUsize>,
        hold_next: Arc<StdMutex<Option<mpsc::Receiver<()>>>>,
    ) -> std::io::Result<()> {
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut request = Vec::new();
        let mut buffer = [0_u8; 512];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let count = stream.read(&mut buffer)?;
            if count == 0 {
                return Ok(());
            }
            request.extend_from_slice(&buffer[..count]);
        }
        let request = String::from_utf8_lossy(&request);
        let snapshot = state.lock().unwrap().clone();
        let hold = hold_next.lock().unwrap().take();
        requests.fetch_add(1, Ordering::AcqRel);
        if let Some(hold) = hold {
            // Released explicitly, or by the endpoint dropping its sender.
            let _ = hold.recv();
        }
        if !snapshot.delay.is_zero() {
            // A fixed slow response, for overlaps that have no visible signal.
            thread::sleep(snapshot.delay);
        }
        let conditional = request.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.eq_ignore_ascii_case("if-none-match")
                    && value.trim() == format!("\"{}\"", snapshot.etag)
            })
        });
        if conditional {
            conditional_requests.fetch_add(1, Ordering::AcqRel);
            stream.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n")?;
        } else if snapshot.status == 200 {
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/graphql\r\nETag: \"{}\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                snapshot.etag,
                snapshot.body.len(),
                snapshot.body
            )?;
        } else {
            write!(
                stream,
                "HTTP/1.1 {} Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                snapshot.status
            )?;
        }
        stream.flush()
    }

    #[ntex::test]
    async fn refresh_fetches_subgraphs_concurrently() {
        let products = MutableEndpoint::new(PRODUCT, "products-v1");
        let reviews = MutableEndpoint::new(REVIEWS, "reviews-v1");
        let configs = [
            StaticSubgraph::new("products", "http://products.test/graphql", products.url()),
            StaticSubgraph::new("reviews", "http://reviews.test/graphql", reviews.url()),
        ];
        let lifecycle = lifecycle(&configs, 1).await;
        let handle = RouterHandle::new(lifecycle.clone());

        // Hold BOTH subgraph responses at the same time. Sequential refresh
        // would stall on `products` and `reviews` would never receive its
        // request until `products` was released; concurrent refresh delivers
        // both requests simultaneously.
        products.set(
            &PRODUCT.replace("name: String!", "name: String!, sku: String"),
            "products-v2",
            200,
        );
        reviews.set(
            &REVIEWS.replace("body: String!", "body: String!, rating: Int"),
            "reviews-v2",
            200,
        );
        products.hold_next_response();
        reviews.hold_next_response();
        let products_target = products.requests() + 1;
        let reviews_target = reviews.requests() + 1;

        let (tx, rx) = futures::channel::oneshot::channel();
        let refreshing = handle.clone();
        hive_router::ntex::rt::spawn(async move {
            let _ = tx.send(refreshing.refresh().await);
        });

        // Both endpoints must receive their refresh requests while both are held.
        hive_router::tokio::time::timeout(
            SETTLE_TIMEOUT,
            futures::future::join(
                products.wait_for_requests(products_target),
                reviews.wait_for_requests(reviews_target),
            ),
        )
        .await
        .expect("refresh must fetch multiple subgraphs concurrently");

        products.release_held_response();
        reviews.release_held_response();
        assert_eq!(
            hive_router::tokio::time::timeout(SETTLE_TIMEOUT, rx)
                .await
                .expect("refresh must finish after endpoints release")
                .unwrap()
                .unwrap(),
            SchemaRefreshOutcome::Activated
        );
        let active = lifecycle.load();
        assert!(active.graph.supergraph_sdl.contains("sku"));
        assert!(active.graph.supergraph_sdl.contains("rating"));
    }

    #[ntex::test]
    async fn execution_targets_skip_dns_for_validated_ip_and_revalidate_domains() {
        #[derive(Debug)]
        struct CountingResolver {
            calls: Arc<std::sync::atomic::AtomicUsize>,
            allow: Arc<std::sync::atomic::AtomicBool>,
        }

        impl crate::HostResolver for CountingResolver {
            fn resolve(
                &self,
                _host: &str,
                _port: u16,
            ) -> futures::future::BoxFuture<'static, Result<Vec<std::net::IpAddr>, RouterError>>
            {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let allow = self.allow.load(std::sync::atomic::Ordering::Acquire);
                Box::pin(async move {
                    if allow {
                        Ok(vec!["127.0.0.1".parse().unwrap()])
                    } else {
                        Ok(vec!["10.0.0.9".parse().unwrap()])
                    }
                })
            }
        }

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let allow = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let policy = Arc::new(
            NetworkPolicy::new()
                .allow_host("127.0.0.1")
                .allow_host("subgraph.internal")
                .allow_port(41000)
                .allow_network("127.0.0.0/8".parse().unwrap())
                .allow_loopback(true)
                .with_resolver(Arc::new(CountingResolver {
                    calls: calls.clone(),
                    allow: allow.clone(),
                })),
        );

        let targets = ExecutionTargets(BTreeMap::from([
            ("static_svc".to_owned(), None),
            (
                "ip_svc".to_owned(),
                Some(ExecutionTarget::new(
                    "http://127.0.0.1:41000/graphql".to_owned(),
                    policy.clone(),
                )),
            ),
            (
                "dns_svc".to_owned(),
                Some(ExecutionTarget::new(
                    "http://subgraph.internal:41000/graphql".to_owned(),
                    policy.clone(),
                )),
            ),
            (
                "denied_ip".to_owned(),
                Some(ExecutionTarget::new(
                    "http://10.0.0.9:41000/graphql".to_owned(),
                    policy,
                )),
            ),
        ]));

        assert!(targets.is_static("static_svc"));
        assert!(!targets.is_static("missing"));
        assert!(!targets.is_static("ip_svc"));
        // Validated IP literal passes without DNS resolution.
        targets
            .validate("ip_svc", "http://127.0.0.1:41000/graphql")
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 0);

        // Unallowlisted IP literal still fails closed.
        assert_eq!(
            targets
                .validate("denied_ip", "http://10.0.0.9:41000/graphql")
                .await
                .unwrap_err()
                .kind(),
            RouterErrorKind::NetworkPolicy
        );

        // Domain target still re-resolves DNS on every call (defending against DNS rebinding).
        targets
            .validate("dns_svc", "http://subgraph.internal:41000/graphql")
            .await
            .unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 1);

        allow.store(false, std::sync::atomic::Ordering::Release);
        assert_eq!(
            targets
                .validate("dns_svc", "http://subgraph.internal:41000/graphql")
                .await
                .unwrap_err()
                .kind(),
            RouterErrorKind::NetworkPolicy
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::Acquire), 2);
    }
}
