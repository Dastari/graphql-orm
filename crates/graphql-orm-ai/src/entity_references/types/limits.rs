//! Per-message and per-use bounds for entity references.

use crate::AiError;

use super::constants::MAXIMUM_ENTITY_REFERENCES;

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
