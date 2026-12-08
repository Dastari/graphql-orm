use std::collections::BTreeMap;
use std::sync::Arc;

use crate::{ProviderCapabilities, ProviderError};

use super::registration::AiLocalHarnessRegistration;

const MAXIMUM_REGISTRATIONS: usize = 128;

/// Immutable logical-model registry for installed harnesses.
///
/// All registrations must expose the same safe provider capability contract so
/// the provider-neutral router cannot mistake a union for model-specific
/// authority. Individual executable details remain inaccessible to model
/// input and GraphQL configuration.
#[derive(Clone)]
pub struct AiLocalHarnessRegistry {
    registrations: Arc<BTreeMap<String, Arc<AiLocalHarnessRegistration>>>,
    capabilities: ProviderCapabilities,
}

impl std::fmt::Debug for AiLocalHarnessRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiLocalHarnessRegistry")
            .field("registration_count", &self.registrations.len())
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

impl AiLocalHarnessRegistry {
    /// Validates and freezes deployment registrations.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an empty/oversized
    /// set, duplicate logical model, invalid registration, or capability
    /// mismatch.
    pub fn new(
        registrations: impl IntoIterator<Item = AiLocalHarnessRegistration>,
    ) -> Result<Self, ProviderError> {
        let mut by_model = BTreeMap::new();
        let mut capabilities = None;
        for registration in registrations {
            registration.validate()?;
            if capabilities
                .as_ref()
                .is_some_and(|expected| expected != registration.capabilities())
            {
                return Err(ProviderError::InvalidConfiguration(
                    "local-harness capabilities differ by registration".to_owned(),
                ));
            }
            capabilities.get_or_insert_with(|| registration.capabilities().clone());
            let model = registration.logical_model().to_owned();
            if by_model.insert(model, Arc::new(registration)).is_some()
                || by_model.len() > MAXIMUM_REGISTRATIONS
            {
                return Err(ProviderError::InvalidConfiguration(
                    "invalid local-harness registry".to_owned(),
                ));
            }
        }
        let capabilities = capabilities.ok_or_else(|| {
            ProviderError::InvalidConfiguration("empty local-harness registry".to_owned())
        })?;
        Ok(Self {
            registrations: Arc::new(by_model),
            capabilities,
        })
    }

    /// Returns one exact deployment registration by server-authored logical
    /// model name.
    pub fn registration(&self, logical_model: &str) -> Option<Arc<AiLocalHarnessRegistration>> {
        self.registrations.get(logical_model).cloned()
    }

    /// Common safe capability contract for every registered model.
    pub fn capabilities(&self) -> &ProviderCapabilities {
        &self.capabilities
    }
}
