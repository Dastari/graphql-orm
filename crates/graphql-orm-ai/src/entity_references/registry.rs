//! Entity-reference limits, kind registry, input validation, and per-use
//! resolution.

use std::{collections::BTreeSet, sync::Arc};

use agql_auth::AuthPrincipal;

use super::{
    envelopes::{handle_model_block, wire_cost},
    types::{
        AiEntityReferenceInput, AiEntityReferenceOutcome, AiEntityReferenceResolver,
        AiEntityReferenceUse, MAXIMUM_ENTITY_REFERENCES, MAXIMUM_KIND_BYTES,
        MAXIMUM_REGISTERED_KINDS,
    },
};
#[cfg(doc)]
use crate::ModelRequest;
use crate::{AiError, AiScope, ModelInputBlock};

/// Bounds applied to the references of one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiEntityReferenceLimits {
    maximum_references: usize,
    maximum_id_bytes: usize,
    maximum_resolved_bytes: usize,
    maximum_total_resolved_bytes: usize,
    maximum_resolutions_per_use: usize,
}

impl Default for AiEntityReferenceLimits {
    fn default() -> Self {
        Self {
            maximum_references: 8,
            maximum_id_bytes: 256,
            maximum_resolved_bytes: 16 * 1024,
            maximum_total_resolved_bytes: 64 * 1024,
            maximum_resolutions_per_use: 16,
        }
    }
}

impl AiEntityReferenceLimits {
    /// Creates validated limits.
    ///
    /// `maximum_resolved_bytes` bounds the data of one reference and
    /// `maximum_total_resolved_bytes` the sum over one use (one submission,
    /// one transcript page or one provider request). Both are measured on the
    /// form a provider adapter sends: the data serialized as JSON and then
    /// embedded in a JSON string, so every `"` and `\` counts twice. The
    /// per-reference bound is also the number of bytes the egress estimator
    /// reserves for each reference block of a provider request, so it enters
    /// the sealed egress manifest and budget estimate of every turn that
    /// carries the reference. The number of
    /// references resolved in one use keeps its default of 16; change it with
    /// [`Self::with_maximum_resolutions_per_use`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] when a limit is zero, the
    /// count exceeds 64, an identifier may exceed 1,024 bytes, the per-message
    /// total is smaller than the per-reference limit, or the total exceeds
    /// 1 MiB.
    pub fn new(
        maximum_references: usize,
        maximum_id_bytes: usize,
        maximum_resolved_bytes: usize,
        maximum_total_resolved_bytes: usize,
    ) -> Result<Self, AiError> {
        if maximum_references == 0
            || maximum_references > MAXIMUM_ENTITY_REFERENCES
            || maximum_id_bytes == 0
            || maximum_id_bytes > 1024
            || maximum_resolved_bytes == 0
            || maximum_total_resolved_bytes < maximum_resolved_bytes
            || maximum_total_resolved_bytes > 1024 * 1024
        {
            return Err(AiError::InvalidConfiguration(
                "invalid entity reference limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_references,
            maximum_id_bytes,
            maximum_resolved_bytes,
            maximum_total_resolved_bytes,
            maximum_resolutions_per_use: Self::default().maximum_resolutions_per_use,
        })
    }

    /// Caps how many stored references one use may resolve.
    ///
    /// A transcript page or a provider request calls the host hook at most
    /// this many times. A provider request counts each distinct reference of
    /// its replayed history and current input once. References beyond the cap
    /// are not resolved and are reported as unavailable, exactly like a denied
    /// reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for zero or more than 256.
    pub fn with_maximum_resolutions_per_use(mut self, maximum: usize) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum) {
            return Err(AiError::InvalidConfiguration(
                "invalid entity reference limits".to_owned(),
            ));
        }
        self.maximum_resolutions_per_use = maximum;
        Ok(self)
    }

    /// Maximum stored references resolved in one use.
    pub const fn maximum_resolutions_per_use(&self) -> usize {
        self.maximum_resolutions_per_use
    }

    /// Maximum references accepted on one message.
    pub const fn maximum_references(&self) -> usize {
        self.maximum_references
    }

    /// Maximum UTF-8 bytes of one reference identifier.
    pub const fn maximum_id_bytes(&self) -> usize {
        self.maximum_id_bytes
    }

    /// Maximum serialized bytes of one reference's resolved data.
    pub const fn maximum_resolved_bytes(&self) -> usize {
        self.maximum_resolved_bytes
    }

    /// Maximum serialized bytes of all resolved data in one use.
    pub const fn maximum_total_resolved_bytes(&self) -> usize {
        self.maximum_total_resolved_bytes
    }
}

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
        if references.len() > self.limits.maximum_references {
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
            if position >= self.limits.maximum_resolutions_per_use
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
                    if bytes > self.limits.maximum_resolved_bytes
                        || total > self.limits.maximum_total_resolved_bytes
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
    /// [`ModelRequest::input`]. The provider-call executor resolves it for
    /// the run's current principal when the request is dispatched, and again
    /// on every later dispatch that replays it.
    pub fn model_input_block(&self, reference: &AiEntityReferenceInput) -> ModelInputBlock {
        handle_model_block(
            reference,
            u64::try_from(self.limits.maximum_resolved_bytes).unwrap_or(u64::MAX),
        )
    }

    fn valid_identifier(&self, id: &str) -> bool {
        !id.is_empty()
            && id.len() <= self.limits.maximum_id_bytes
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
