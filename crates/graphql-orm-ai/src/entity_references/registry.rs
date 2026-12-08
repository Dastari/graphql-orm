//! Entity-reference kind registry, validation, resolution, and wire-cost measurement.

use std::{collections::BTreeSet, sync::Arc};

use agql_auth::AuthPrincipal;
use serde_json::Value;

use crate::{AiError, AiScope, ModelInputBlock};

use super::AiEntityReferenceOutcome;
use super::envelopes::handle_model_block;
use super::types::{
    AiEntityReferenceInput, AiEntityReferenceLimits, AiEntityReferenceResolver,
    AiEntityReferenceUse, MAXIMUM_KIND_BYTES, MAXIMUM_REGISTERED_KINDS,
};

/// Closed set of reference kinds a deployment accepts, with their resolver.
///
/// Without a registry a session service rejects every message that carries a
/// reference.
#[derive(Clone)]
pub struct AiEntityReferenceRegistry {
    kinds: BTreeSet<String>,
    /// Host hook. Not a principal resolver: it never establishes identity.
    hook: Arc<dyn AiEntityReferenceResolver>,
    limits: AiEntityReferenceLimits,
}

impl std::fmt::Debug for AiEntityReferenceRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiEntityReferenceRegistry")
            .field("kinds", &self.kinds)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl AiEntityReferenceRegistry {
    /// Declares the accepted kinds and the hook that resolves them.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when no kind is declared,
    /// more than 256 are, a kind repeats, or a kind is not 1 to 64 ASCII
    /// letters, digits, `_`, `-` or `.` starting with a letter.
    pub fn new(
        kinds: impl IntoIterator<Item = impl Into<String>>,
        resolver: Arc<dyn AiEntityReferenceResolver>,
    ) -> Result<Self, AiError> {
        let mut declared = BTreeSet::new();
        for kind in kinds {
            let kind = kind.into();
            if !valid_kind(&kind) || !declared.insert(kind) {
                return Err(AiError::InvalidConfiguration(
                    "invalid entity reference kind registry".to_owned(),
                ));
            }
        }
        if declared.is_empty() || declared.len() > MAXIMUM_REGISTERED_KINDS {
            return Err(AiError::InvalidConfiguration(
                "invalid entity reference kind registry".to_owned(),
            ));
        }
        Ok(Self {
            kinds: declared,
            hook: resolver,
            limits: AiEntityReferenceLimits::default(),
        })
    }

    /// Replaces the default limits.
    #[must_use]
    pub const fn with_limits(mut self, limits: AiEntityReferenceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Returns the configured limits.
    pub const fn limits(&self) -> AiEntityReferenceLimits {
        self.limits
    }

    /// Returns whether `kind` is registered.
    pub fn accepts(&self, kind: &str) -> bool {
        self.kinds.contains(kind)
    }

    /// Checks shape, kinds, count and uniqueness before anything is resolved.
    ///
    /// The checks depend only on the submitted values and the static
    /// registry, so a rejection reveals nothing about any entity.
    pub(crate) fn validate(&self, references: &[AiEntityReferenceInput]) -> Result<(), AiError> {
        if references.len() > self.limits.maximum_references() {
            return Err(AiError::InvalidInput(
                "too many entity references".to_owned(),
            ));
        }
        let mut seen = BTreeSet::new();
        for reference in references {
            if !self.accepts(&reference.kind) {
                return Err(AiError::InvalidInput(
                    "unknown entity reference kind".to_owned(),
                ));
            }
            if !self.valid_identifier(&reference.id) {
                return Err(AiError::InvalidInput(
                    "invalid entity reference identifier".to_owned(),
                ));
            }
            if !seen.insert(reference) {
                return Err(AiError::InvalidInput(
                    "duplicate entity reference".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Resolves stored or submitted references for one use, as `principal`.
    ///
    /// Use this to show references to the principal reading a transcript.
    /// Call it with the principal that is current for the read, never with
    /// one captured earlier. It is not how a provider request is filled: a
    /// request carries handles ([`Self::model_input_block`]) and the
    /// provider-call executor resolves them at dispatch.
    ///
    /// The returned values hold what the principal may read now. They are not
    /// `Clone`, and their `Debug` output is redacted; do not store what
    /// [`AiEntityReferenceUse::view_content`] returns.
    ///
    /// Every entry of `references` yields one [`AiEntityReferenceUse`], in
    /// order. A reference is unavailable when its kind is no longer
    /// registered, it is malformed, the hook returns nothing or fails, its
    /// data exceeds the per-reference limit or would exceed the per-use total,
    /// or it lies beyond
    /// [`AiEntityReferenceLimits::maximum_resolutions_per_use`]. All of those
    /// produce the same marker; the hook is not called for references beyond
    /// the cap.
    pub async fn resolve_for_use(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        references: &[AiEntityReferenceInput],
    ) -> Vec<AiEntityReferenceUse> {
        self.resolve_outcomes(principal, scope, references)
            .await
            .into_iter()
            .zip(references)
            .map(|(outcome, reference)| {
                AiEntityReferenceUse::new(
                    reference.clone(),
                    match outcome {
                        AiEntityReferenceOutcome::Resolved { data } => Some(data),
                        AiEntityReferenceOutcome::Unavailable
                        | AiEntityReferenceOutcome::TooLarge => None,
                    },
                )
            })
            .collect()
    }

    /// Resolves each reference in order, keeping why one produced nothing.
    pub(crate) async fn resolve_outcomes(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        references: &[AiEntityReferenceInput],
    ) -> Vec<AiEntityReferenceOutcome> {
        let mut outcomes = Vec::with_capacity(references.len());
        let mut total_bytes = 0_usize;
        for (position, reference) in references.iter().enumerate() {
            if position >= self.limits.maximum_resolutions_per_use()
                || !self.accepts(&reference.kind)
                || !self.valid_identifier(&reference.id)
            {
                outcomes.push(AiEntityReferenceOutcome::Unavailable);
                continue;
            }
            let resolved = self
                .hook
                .resolve(principal, scope, reference)
                .await
                .ok()
                .flatten();
            let outcome = match resolved {
                None => AiEntityReferenceOutcome::Unavailable,
                Some(resolved) => {
                    let bytes = usize::try_from(wire_cost(resolved.data())).unwrap_or(usize::MAX);
                    let total = total_bytes.saturating_add(bytes);
                    if bytes > self.limits.maximum_resolved_bytes()
                        || total > self.limits.maximum_total_resolved_bytes()
                    {
                        AiEntityReferenceOutcome::TooLarge
                    } else {
                        total_bytes = total;
                        AiEntityReferenceOutcome::Resolved {
                            data: resolved.into_data(),
                        }
                    }
                }
            };
            outcomes.push(outcome);
        }
        outcomes
    }

    /// Builds the provider-input block for one stored reference.
    ///
    /// The block is a handle. It names the reference and records how many
    /// bytes to reserve for its data
    /// ([`AiEntityReferenceLimits::maximum_resolved_bytes`]); it carries no
    /// data and may be cloned, stored and logged. Put it in
    /// [`ModelRequest::input`](crate::ModelRequest::input). The provider-call
    /// executor resolves it for the run's current principal when the request
    /// is dispatched, and again on every later dispatch that replays it.
    pub fn model_input_block(&self, reference: &AiEntityReferenceInput) -> ModelInputBlock {
        handle_model_block(
            reference,
            u64::try_from(self.limits.maximum_resolved_bytes()).unwrap_or(u64::MAX),
        )
    }

    fn valid_identifier(&self, id: &str) -> bool {
        !id.is_empty()
            && id.len() <= self.limits.maximum_id_bytes()
            && !id
                .chars()
                .any(|character| character.is_control() || matches!(character, '"' | '\\'))
    }
}

fn valid_kind(kind: &str) -> bool {
    !kind.is_empty()
        && kind.len() <= MAXIMUM_KIND_BYTES
        && kind.as_bytes()[0].is_ascii_alphabetic()
        && kind
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// Bytes `value` occupies on a provider wire in the costliest form an adapter
/// uses: serialized as JSON, then embedded in a JSON string.
pub(super) fn wire_cost(value: &Value) -> u64 {
    serde_json::to_string(value)
        .ok()
        .and_then(|text| serde_json::to_string(&text).ok())
        .and_then(|embedded| u64::try_from(embedded.len()).ok())
        .unwrap_or(u64::MAX)
}
