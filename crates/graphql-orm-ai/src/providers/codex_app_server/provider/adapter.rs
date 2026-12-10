use std::sync::Arc;

use agql_auth::Clock;

use super::super::registration::AiCodexAppServerRegistration;
use super::super::run_pool::AiCodexAppServerRunPool;
use super::deletion::AiCodexAppServerProviderSessionDeletionService;
use crate::{ModelBuiltinTool, ModelRequest, ProviderError};

/// Strict Codex app-server provider adapter.
///
/// The default registration is tool-free and starts fresh ephemeral threads.
/// An exact provider-session turn may instead resume a protected cursor, and
/// an explicit experimental registration may offer reviewed dynamic tools
/// whose execution remains coordinator-owned. Native web search is a separate
/// default-off built-in. Other provider built-ins, stateless conversation
/// continuations, attachments, structured output, and raw reasoning remain
/// unavailable.
#[derive(Clone, Debug)]
pub struct AiCodexAppServerProvider {
    pub(super) registration: Arc<AiCodexAppServerRegistration>,
    pub(in crate::providers::codex_app_server) pool: AiCodexAppServerRunPool,
}

impl AiCodexAppServerProvider {
    /// Creates a provider bound to one immutable registration and process
    /// pool.
    pub fn new(
        registration: Arc<AiCodexAppServerRegistration>,
        pool: AiCodexAppServerRunPool,
    ) -> Self {
        Self { registration, pool }
    }

    /// Exact immutable deployment registration.
    pub fn registration(&self) -> &AiCodexAppServerRegistration {
        &self.registration
    }

    /// Creates the exact retained-thread cleanup adapter using the host's
    /// trusted clock.
    pub fn provider_session_deletion_service(
        &self,
        clock: Arc<dyn Clock>,
    ) -> AiCodexAppServerProviderSessionDeletionService {
        AiCodexAppServerProviderSessionDeletionService::new(
            self.registration.clone(),
            self.pool.clone(),
            clock,
        )
    }
}

pub(super) fn validate_registration_web_search(
    registration: &AiCodexAppServerRegistration,
    request: &ModelRequest,
) -> Result<(), ProviderError> {
    let requested = request
        .builtin_tools
        .iter()
        .any(|tool| matches!(tool, ModelBuiltinTool::WebSearch { .. }));
    if requested && !registration.launch_profile().web_search_enabled() {
        return Err(ProviderError::Unsupported);
    }
    Ok(())
}
