use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};

use super::super::super::{AiCodexAppServerVersionObservation, AiCodexAppServerVersionReadiness};
use super::super::process::{AiCodexAppServerLaunchedProcess, AiCodexAppServerRunProcessFactory};
use super::super::registration::{
    AiCodexAppServerLaunchProfile, AiCodexAppServerRegistration, AiCodexAppServerRunLimits,
};
use super::super::turn_input::AiCodexAppServerWebSearchTurnConfig;
use crate::{AiProviderRunBinding, ModelReasoningEffort, ModelToolDefinition};

/// Bounded process pool retaining at most one app-server process per exact
/// claimed-run binding.
///
/// Processes are never shared across bindings. A run freezes its registration
/// identity on first use, rejects concurrent turns, and requires explicit
/// close at every coordinator terminal boundary. This pool contains no
/// durable resume cursor and never resumes a provider thread after restart.
#[derive(Clone)]
pub struct AiCodexAppServerRunPool {
    pub(in super::super) inner: Arc<RunPoolInner>,
}

impl std::fmt::Debug for AiCodexAppServerRunPool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiCodexAppServerRunPool")
            .field("limits", &self.inner.limits)
            .finish_non_exhaustive()
    }
}

pub(in super::super) struct RunPoolInner {
    pub(in super::super) factory: Arc<dyn AiCodexAppServerRunProcessFactory>,
    pub(in super::super) limits: AiCodexAppServerRunLimits,
    pub(in super::super) admission: Arc<Semaphore>,
    pub(in super::super) registration_identities: Mutex<BTreeMap<AiProviderRunBinding, String>>,
    pub(in super::super) entries: Mutex<BTreeMap<AiProviderRunBinding, Arc<RunEntry>>>,
}

pub(in super::super) struct RunEntry {
    pub(super) registration_identity: String,
    pub(super) process: Arc<AiCodexAppServerLaunchedProcess>,
    pub(super) _admission: OwnedSemaphorePermit,
    pub(super) turn_count: AtomicU32,
    pub(in super::super) turn_active: AtomicBool,
    pub(super) poisoned: AtomicBool,
    /// Dynamic tool calls currently executing through the coordinator-owned
    /// responder for this exact run process.
    pub(in super::super) dynamic_tool_calls_in_flight: AtomicU64,
    /// Closes the race between beginning interruption and checking the
    /// in-flight counter after the provider acknowledgement.
    pub(in super::super) interrupt_started: AtomicBool,
    /// Remembers a tool call dispatched after interruption began. Once set it
    /// is never cleared: that ordering is outside the measured settlement
    /// evidence even if the responder finishes before the acknowledgement.
    pub(in super::super) dynamic_tool_call_after_interrupt: AtomicBool,
    pub(super) empty_thread: Mutex<EmptyThreadActivation>,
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
}
