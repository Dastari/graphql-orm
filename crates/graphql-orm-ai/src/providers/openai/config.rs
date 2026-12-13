//! Responses adapter configuration, flavors, and compatible-route binding.

use std::collections::BTreeSet;
use std::time::Duration;

use crate::{ModelReasoningEffortProfile, SecretRef};
#[cfg(feature = "provider-openai-core")]
use crate::{ProviderCapabilities, ProviderError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ResponsesFlavor {
    OpenAi,
    XAi,
    Compatible,
}

#[cfg(feature = "provider-openai-compatible-core")]
#[derive(Clone, Debug)]
pub(in crate::providers) struct CompatibleRouteBinding {
    pub(in crate::providers) profile_id: String,
    pub(in crate::providers) destination: String,
    pub(in crate::providers) retention: String,
}

/// Native OpenAI adapter configuration. Credential plaintext is never stored
/// in this structure.
#[derive(Clone, Debug)]
pub struct OpenAiProviderConfig {
    /// Secret-store reference resolved immediately before each request.
    pub credential: SecretRef,
    /// Optional OpenAI organization header.
    pub organization: Option<String>,
    /// Optional OpenAI project header.
    pub project: Option<String>,
    /// Overall HTTP request/stream timeout.
    pub timeout: Duration,
    /// Whether OpenAI may retain the response object. Defaults to false so the
    /// local session remains canonical.
    pub store_responses: bool,
    /// Exact reviewed models permitted to use native `tool_search` deferred
    /// loading. Empty disables native tool search.
    pub native_tool_search_models: BTreeSet<String>,
    /// Exact reviewed model-specific reasoning-effort profiles.
    ///
    /// Empty preserves existing provider-default behavior and rejects every
    /// explicit effort selection.
    pub reasoning_effort_profiles: Vec<ModelReasoningEffortProfile>,
}

impl OpenAiProviderConfig {
    /// Creates secure defaults for the native Responses endpoint.
    #[cfg(feature = "provider-openai-core")]
    pub fn new(credential: SecretRef) -> Self {
        Self {
            credential,
            organization: None,
            project: None,
            timeout: Duration::from_secs(120),
            store_responses: false,
            native_tool_search_models: BTreeSet::new(),
            reasoning_effort_profiles: Vec::new(),
        }
    }

    /// Installs exact reviewed model-specific reasoning-effort profiles.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for duplicate exact
    /// model declarations. Individual profiles are already validated by
    /// [`ModelReasoningEffortProfile::new`].
    #[cfg(feature = "provider-openai-core")]
    pub fn with_reasoning_effort_profiles(
        mut self,
        profiles: Vec<ModelReasoningEffortProfile>,
    ) -> Result<Self, ProviderError> {
        ProviderCapabilities {
            reasoning_effort_profiles: profiles.clone(),
            ..ProviderCapabilities::default()
        }
        .validate()?;
        self.reasoning_effort_profiles = profiles;
        Ok(self)
    }

    /// Enables native deferred tool search only for exact reviewed model IDs.
    ///
    /// # Errors
    ///
    /// Rejects an empty, oversized, duplicate, or control-bearing model set.
    #[cfg(feature = "provider-openai-core")]
    pub fn with_native_tool_search_models(
        mut self,
        models: impl IntoIterator<Item = String>,
    ) -> Result<Self, ProviderError> {
        let models = models.into_iter().collect::<Vec<_>>();
        let unique = models.iter().cloned().collect::<BTreeSet<_>>();
        if models.is_empty()
            || models.len() != unique.len()
            || models.len() > 64
            || models.iter().any(|model| {
                model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control)
            })
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI native tool-search models are invalid".to_owned(),
            ));
        }
        self.native_tool_search_models = unique;
        Ok(self)
    }
}
