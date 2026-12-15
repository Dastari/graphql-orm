//! Provider adapters keyed by adapter identity, and their explicit routes.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::provider::{ProviderAdapterMap, valid_profile_id};
use crate::{
    AiError, AiProvider, AiProviderCallResult, AiSessionExecutionSelection, ProviderAdapterId,
    ProviderError, ProviderKind,
};

use super::types::AiRuntime;

/// Registered adapters of one runtime.
#[derive(Default)]
pub(super) struct ProviderRegistry {
    adapters: ProviderAdapterMap<Arc<dyn AiProvider>>,
    /// Host routing profiles that differ from the adapter's own profile.
    routes: BTreeMap<(ProviderKind, String), ProviderAdapterId>,
}

impl ProviderRegistry {
    pub(super) fn insert(
        &mut self,
        provider: Arc<dyn AiProvider>,
    ) -> Result<ProviderAdapterId, AiError> {
        let id = provider.adapter_id();
        self.adapters.insert(id.clone(), provider)?;
        Ok(id)
    }

    pub(super) fn insert_route(
        &mut self,
        profile_id: String,
        adapter: ProviderAdapterId,
    ) -> Result<(), AiError> {
        if !valid_profile_id(&profile_id) || profile_id.trim() != profile_id {
            return Err(AiError::InvalidConfiguration(
                "invalid provider execution route".to_owned(),
            ));
        }
        let key = (adapter.kind().clone(), profile_id);
        if self.routes.contains_key(&key) {
            return Err(AiError::AlreadyExists(
                "provider execution route".to_owned(),
            ));
        }
        self.routes.insert(key, adapter);
        Ok(())
    }

    /// Refuses a route to an unregistered adapter, and a route whose name is
    /// already the profile of a different registered adapter.
    pub(super) fn validate_routes(&self) -> Result<(), AiError> {
        for ((kind, profile_id), adapter) in &self.routes {
            if self.adapters.get(adapter).is_none() {
                return Err(AiError::InvalidConfiguration(
                    "provider execution route names an unregistered adapter".to_owned(),
                ));
            }
            if self
                .adapters
                .resolve(kind, profile_id)
                .is_some_and(|(id, _)| id != adapter)
            {
                return Err(AiError::InvalidConfiguration(
                    "provider execution route is ambiguous with a registered adapter".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// The adapter with exactly this identity.
    pub(super) fn get(
        &self,
        id: &ProviderAdapterId,
    ) -> Result<&Arc<dyn AiProvider>, ProviderError> {
        let provider = self.adapters.get(id).ok_or(ProviderError::UnknownAdapter)?;
        require_unchanged_identity(id, provider)?;
        Ok(provider)
    }

    /// The one adapter that serves a stored or manifest kind and profile.
    pub(super) fn resolve(
        &self,
        kind: &ProviderKind,
        profile_id: &str,
    ) -> Result<(&ProviderAdapterId, &Arc<dyn AiProvider>), ProviderError> {
        let (id, provider) = self
            .adapters
            .resolve(kind, profile_id)
            .ok_or(ProviderError::UnknownAdapter)?;
        require_unchanged_identity(id, provider)?;
        Ok((id, provider))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&ProviderAdapterId, &Arc<dyn AiProvider>)> {
        self.adapters.iter()
    }

    fn resolve_selection(
        &self,
        selection: &AiSessionExecutionSelection,
    ) -> Option<&ProviderAdapterId> {
        let kind = selection.provider_kind();
        self.routes
            .get(&(kind.clone(), selection.profile_id().to_owned()))
            .or_else(|| {
                self.adapters
                    .resolve(&kind, selection.profile_id())
                    .map(|(id, _)| id)
            })
    }
}

/// An adapter must keep the identity it was registered with.
pub(super) fn require_unchanged_identity(
    id: &ProviderAdapterId,
    provider: &Arc<dyn AiProvider>,
) -> Result<(), ProviderError> {
    if provider.adapter_id() == *id {
        Ok(())
    } else {
        Err(ProviderError::InvalidConfiguration(
            "provider registry identity mismatch".to_owned(),
        ))
    }
}

impl AiRuntime {
    /// Identities of all registered provider adapters, in a stable order.
    pub fn provider_adapters(&self) -> impl Iterator<Item = &ProviderAdapterId> {
        self.providers.iter().map(|(id, _)| id)
    }

    /// The one adapter that serves `profile_id` of `kind`.
    ///
    /// This is the rule that routes every call: the profile-bound adapter with
    /// exactly this profile, or the kind-wide adapter when the kind has one.
    /// `None` means that no adapter serves the pair. A caller must refuse then;
    /// the runtime never substitutes another adapter of the same kind.
    pub fn provider_adapter(
        &self,
        kind: &ProviderKind,
        profile_id: &str,
    ) -> Option<&ProviderAdapterId> {
        self.providers
            .resolve(kind, profile_id)
            .ok()
            .map(|(id, _)| id)
    }

    /// The adapter that a frozen session execution selection routes to.
    ///
    /// The selection's profile is a host routing name. It resolves through the
    /// routes of [`crate::AiRuntimeBuilder::execution_route`] first, and
    /// otherwise as a provider profile with the rule of
    /// [`Self::provider_adapter`]. `None` means that the selection names no
    /// registered adapter and the run must be refused.
    pub fn provider_adapter_for_selection(
        &self,
        selection: &AiSessionExecutionSelection,
    ) -> Option<&ProviderAdapterId> {
        self.providers.resolve_selection(selection)
    }

    /// Number of adapters registered for `kind`. With more than one, a turn
    /// and a tool call must match the adapter that their selection routes to.
    pub(crate) fn provider_adapter_count(&self, kind: &ProviderKind) -> usize {
        self.providers.adapters.count_of_kind(kind)
    }

    /// Refuses a tool call that came from another adapter than the one its
    /// session selected.
    ///
    /// The kind and model are compared where the provenance is built. With at
    /// most one adapter of the kind there is no second adapter to confuse it
    /// with, so a host routing name without a route stays valid.
    pub(crate) fn require_selected_adapter(
        &self,
        encoded_selection: Option<&str>,
        result: &AiProviderCallResult,
    ) -> Result<(), AiError> {
        let Some(encoded_selection) = encoded_selection else {
            return Ok(());
        };
        if self
            .providers
            .adapters
            .count_of_kind(result.provider_kind())
            <= 1
        {
            return Ok(());
        }
        let selection = AiSessionExecutionSelection::decode(encoded_selection)?;
        let called = self.provider_adapter(
            result.provider_kind(),
            &result.model_inference_manifest().provider_profile_id,
        );
        if called.is_some() && called == self.provider_adapter_for_selection(&selection) {
            Ok(())
        } else {
            Err(AiError::Conflict)
        }
    }
}
