//! Typed identity of a provider adapter and the exact lookup built on it.

use std::collections::BTreeMap;

use crate::AiError;

use super::ProviderKind;

const MAXIMUM_PROFILE_BYTES: usize = 200;

/// Identity of one provider adapter that is registered in a runtime.
///
/// [`ProviderKind`] names a provider family. Several adapters can share a
/// family: every installed local harness has the kind
/// [`ProviderKind::LocalHarness`]. The adapter identity therefore also says
/// which provider profile the adapter serves:
///
/// - [`Self::for_kind`] is a *kind-wide* adapter. It is the only adapter of
///   its kind in a runtime and serves every profile of that kind. The HTTP
///   adapters of this crate are kind-wide.
/// - [`Self::for_profile`] is a *profile-bound* adapter. It serves exactly one
///   profile, and other profile-bound adapters of the same kind can be
///   registered beside it. The Codex app-server and Grok ACP adapters are
///   bound to the profile of their registration.
///
/// The identity is a routing key made of deployment-owned names. It grants no
/// egress, budget, tool or session authority. It is not stored: durable rows
/// and egress manifests keep the provider kind and the provider profile ID,
/// and a runtime resolves the adapter from exactly those two values.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProviderAdapterId {
    kind: ProviderKind,
    profile_id: Option<String>,
}

impl ProviderAdapterId {
    /// Identity of the only adapter of `kind`.
    pub const fn for_kind(kind: ProviderKind) -> Self {
        Self {
            kind,
            profile_id: None,
        }
    }

    /// Identity of the adapter that serves exactly one provider profile.
    ///
    /// `profile_id` is the value that egress manifests and retained-session
    /// descriptors carry as their provider profile ID.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for a blank profile ID, one
    /// over 200 bytes, or one with control characters.
    pub fn for_profile(kind: ProviderKind, profile_id: impl Into<String>) -> Result<Self, AiError> {
        let profile_id = profile_id.into();
        if !valid_profile_id(&profile_id) {
            return Err(AiError::InvalidConfiguration(
                "invalid provider adapter profile".to_owned(),
            ));
        }
        Ok(Self {
            kind,
            profile_id: Some(profile_id),
        })
    }

    /// Identity for the profile of a registration that was already validated
    /// with a rule at least as strict as [`Self::for_profile`].
    #[cfg(any(
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp",
        feature = "provider-claude-code",
        feature = "provider-antigravity-acp"
    ))]
    pub(crate) fn for_registered_profile(kind: ProviderKind, profile_id: &str) -> Self {
        debug_assert!(valid_profile_id(profile_id));
        Self {
            kind,
            profile_id: Some(profile_id.to_owned()),
        }
    }

    /// Provider family.
    pub const fn kind(&self) -> &ProviderKind {
        &self.kind
    }

    /// The one profile this adapter serves, or `None` for a kind-wide adapter.
    pub fn profile_id(&self) -> Option<&str> {
        self.profile_id.as_deref()
    }
}

pub(crate) fn valid_profile_id(profile_id: &str) -> bool {
    !profile_id.trim().is_empty()
        && profile_id.len() <= MAXIMUM_PROFILE_BYTES
        && !profile_id.chars().any(char::is_control)
}

/// Values keyed by adapter identity, with one exact lookup rule.
///
/// A kind holds either one kind-wide entry or any number of profile-bound
/// entries, never both. A kind and profile therefore resolve to at most one
/// entry, and there is nothing to fall back to.
pub(crate) struct ProviderAdapterMap<T>(BTreeMap<ProviderAdapterId, T>);

impl<T> Default for ProviderAdapterMap<T> {
    fn default() -> Self {
        Self(BTreeMap::new())
    }
}

impl<T> ProviderAdapterMap<T> {
    /// Adds one entry.
    ///
    /// # Errors
    ///
    /// Refuses a duplicate identity, and a kind-wide entry beside a
    /// profile-bound entry of the same kind.
    pub(crate) fn insert(&mut self, id: ProviderAdapterId, value: T) -> Result<(), AiError> {
        if self.0.contains_key(&id) {
            return Err(AiError::AlreadyExists(match id.profile_id() {
                None => format!("provider {:?}", id.kind()),
                Some(profile_id) => format!("provider {:?} profile {profile_id}", id.kind()),
            }));
        }
        if self.0.keys().any(|other| {
            other.kind == id.kind && other.profile_id.is_none() != id.profile_id.is_none()
        }) {
            return Err(AiError::InvalidConfiguration(format!(
                "provider {:?} has a kind-wide adapter beside a profile-bound adapter",
                id.kind()
            )));
        }
        self.0.insert(id, value);
        Ok(())
    }

    /// The entry with exactly this identity.
    pub(crate) fn get(&self, id: &ProviderAdapterId) -> Option<&T> {
        self.0.get(id)
    }

    /// The one entry that serves `profile_id` of `kind`.
    pub(crate) fn resolve(
        &self,
        kind: &ProviderKind,
        profile_id: &str,
    ) -> Option<(&ProviderAdapterId, &T)> {
        self.0.iter().find(|(id, _)| {
            id.kind == *kind
                && id
                    .profile_id
                    .as_deref()
                    .is_none_or(|bound| bound == profile_id)
        })
    }

    /// Number of entries of one kind.
    pub(crate) fn count_of_kind(&self, kind: &ProviderKind) -> usize {
        self.0.keys().filter(|id| id.kind == *kind).count()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&ProviderAdapterId, &T)> {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound(profile_id: &str) -> ProviderAdapterId {
        ProviderAdapterId::for_profile(ProviderKind::LocalHarness, profile_id)
            .expect("test profile should validate")
    }

    #[test]
    fn profile_bound_entries_resolve_exactly_and_never_fall_back() {
        let mut map = ProviderAdapterMap::default();
        map.insert(bound("codex"), 1).expect("first harness");
        map.insert(bound("grok"), 2).expect("second harness");
        let resolve = |kind: &ProviderKind, profile: &str| {
            map.resolve(kind, profile).map(|(_, value)| *value)
        };
        assert_eq!(resolve(&ProviderKind::LocalHarness, "codex"), Some(1));
        assert_eq!(resolve(&ProviderKind::LocalHarness, "grok"), Some(2));
        for unknown in ["", "Codex", "codex ", "codex/2", "other"] {
            assert_eq!(resolve(&ProviderKind::LocalHarness, unknown), None);
        }
        assert_eq!(resolve(&ProviderKind::OpenAi, "codex"), None);
        // The family alone does not name one of several harnesses.
        assert!(
            map.get(&ProviderAdapterId::for_kind(ProviderKind::LocalHarness))
                .is_none()
        );
        assert_eq!(map.count_of_kind(&ProviderKind::LocalHarness), 2);
    }

    #[test]
    fn a_kind_wide_entry_serves_every_profile_of_its_own_kind_only() {
        let mut map = ProviderAdapterMap::default();
        map.insert(ProviderAdapterId::for_kind(ProviderKind::OpenAi), 1)
            .expect("kind-wide adapter");
        assert!(map.resolve(&ProviderKind::OpenAi, "eu").is_some());
        assert!(map.resolve(&ProviderKind::OpenAi, "us").is_some());
        assert!(map.resolve(&ProviderKind::Xai, "eu").is_none());
    }

    #[test]
    fn ambiguous_registrations_are_refused_in_either_order() {
        let kind_wide = ProviderAdapterId::for_kind(ProviderKind::LocalHarness);
        let mut map = ProviderAdapterMap::default();
        map.insert(bound("codex"), 1).expect("first harness");
        assert!(matches!(
            map.insert(bound("codex"), 2),
            Err(AiError::AlreadyExists(_))
        ));
        assert!(matches!(
            map.insert(kind_wide.clone(), 3),
            Err(AiError::InvalidConfiguration(_))
        ));
        assert_eq!(map.get(&bound("codex")), Some(&1));

        let mut map = ProviderAdapterMap::default();
        map.insert(kind_wide.clone(), 1).expect("kind-wide adapter");
        assert!(matches!(
            map.insert(kind_wide, 2),
            Err(AiError::AlreadyExists(_))
        ));
        assert!(matches!(
            map.insert(bound("codex"), 3),
            Err(AiError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn malformed_profiles_are_refused() {
        for profile in ["", "  ", "line\nbreak", &"p".repeat(201)] {
            assert!(ProviderAdapterId::for_profile(ProviderKind::LocalHarness, profile).is_err());
        }
    }
}
