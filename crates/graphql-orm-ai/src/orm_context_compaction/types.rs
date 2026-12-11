use std::fmt;

use serde::{Deserialize, Serialize};
use time::Duration;
use uuid::Uuid;

use crate::orm_runs::PreparedContextCheckpointSource;
use crate::persistence::AiContextCheckpointRecord;
use crate::{AiDataSourceRef, AiError, AiRunLease, AiScope, ModelRequest};

/// Deployment hard limits for one protected context-compaction step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiContextCompactionLimits {
    pub(super) maximum_source_messages: usize,
    pub(super) maximum_source_blocks: usize,
    pub(super) maximum_source_bytes: usize,
    pub(super) maximum_summary_bytes: usize,
    pub(super) maximum_summary_tokens: u64,
    pub(super) maximum_checkpoints_per_session: usize,
    pub(super) minimum_recent_messages: usize,
    pub(super) maximum_principal_age: Duration,
}

impl AiContextCompactionLimits {
    /// Creates validated compaction limits.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless message, block,
    /// source, summary, checkpoint, recent-message, token, and principal-age
    /// limits are positive and within the crate's fixed safety ceilings.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        maximum_source_messages: usize,
        maximum_source_blocks: usize,
        maximum_source_bytes: usize,
        maximum_summary_bytes: usize,
        maximum_summary_tokens: u64,
        maximum_checkpoints_per_session: usize,
        minimum_recent_messages: usize,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if !(1..=256).contains(&maximum_source_messages)
            || !(1..=4_096).contains(&maximum_source_blocks)
            || !(1..=64 * 1024 * 1024).contains(&maximum_source_bytes)
            || !(1..=16 * 1024 * 1024).contains(&maximum_summary_bytes)
            || !(1..=1_000_000).contains(&maximum_summary_tokens)
            || !(1..=5_000).contains(&maximum_checkpoints_per_session)
            || !(1..=10_000).contains(&minimum_recent_messages)
            || !maximum_principal_age.is_positive()
        {
            return Err(AiError::InvalidConfiguration(
                "invalid context-compaction limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_source_messages,
            maximum_source_blocks,
            maximum_source_bytes,
            maximum_summary_bytes,
            maximum_summary_tokens,
            maximum_checkpoints_per_session,
            minimum_recent_messages,
            maximum_principal_age,
        })
    }
}

impl Default for AiContextCompactionLimits {
    fn default() -> Self {
        Self {
            maximum_source_messages: 128,
            maximum_source_blocks: 512,
            maximum_source_bytes: 4 * 1024 * 1024,
            maximum_summary_bytes: 256 * 1024,
            maximum_summary_tokens: 64 * 1024,
            maximum_checkpoints_per_session: 100,
            minimum_recent_messages: 4,
            maximum_principal_age: Duration::minutes(5),
        }
    }
}

/// Redacted provenance for one directly summarized message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiContextSourceMessage {
    pub(super) message_id: Uuid,
    pub(super) sequence: i64,
    pub(super) role: String,
    pub(super) block_ids: Vec<Uuid>,
}

impl AiContextSourceMessage {
    /// Message identifier.
    pub const fn message_id(&self) -> Uuid {
        self.message_id
    }

    /// Stable session message sequence.
    pub const fn sequence(&self) -> i64 {
        self.sequence
    }

    /// Canonical user or assistant role.
    pub fn role(&self) -> &str {
        &self.role
    }

    /// Ordered content-block identifiers bound into the checkpoint.
    pub fn block_ids(&self) -> &[Uuid] {
        &self.block_ids
    }
}

/// Exact, protected compaction input ready for the ordinary provider-call
/// executor.
///
/// This value contains opened conversational content and must remain inside
/// the trusted backend. It grants no provider authority: callers must build an
/// [`crate::AiProviderCallPlan`] whose model-inference manifest contains the
/// exact [`Self::egress_sources`] and execute it with [`Self::lease`].
pub struct AiPreparedContextCompaction {
    pub(super) lease: AiRunLease,
    pub(super) checkpoint_id: Uuid,
    pub(super) scope: AiScope,
    pub(super) selection: crate::AiSessionExecutionSelection,
    pub(super) request: ModelRequest,
    pub(super) egress_sources: Vec<AiDataSourceRef>,
    pub(super) estimated_source_bytes: u64,
    pub(super) estimated_source_tokens: u64,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) parent: Option<AiContextCheckpointRecord>,
    pub(super) sources: Vec<PreparedContextCheckpointSource>,
    pub(super) provenance: Vec<AiContextSourceMessage>,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
    pub(super) limits: AiContextCompactionLimits,
}

impl fmt::Debug for AiPreparedContextCompaction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiPreparedContextCompaction")
            .field("session_id", &self.lease.session_id())
            .field("run_id", &self.lease.run_id())
            .field("checkpoint_id", &self.checkpoint_id)
            .field("provider_kind", &self.selection.provider_kind())
            .field("provider_model", &self.request.model)
            .field("through_sequence", &self.through_sequence)
            .field("source_hash", &self.source_hash)
            .field("source_message_count", &self.sources.len())
            .finish_non_exhaustive()
    }
}

impl AiPreparedContextCompaction {
    /// Renewed current lease that must execute the provider request.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Exact provider-neutral request. Its content is sensitive.
    pub fn model_request(&self) -> &ModelRequest {
        &self.request
    }

    /// Exact pinned profile ID required in the model-inference manifest.
    pub fn provider_profile_id(&self) -> &str {
        self.selection.profile_id()
    }

    /// Exact redacted source set required in the model-inference manifest.
    pub fn egress_sources(&self) -> &[AiDataSourceRef] {
        &self.egress_sources
    }

    /// Exact serialized source bytes placed in the request input.
    pub const fn estimated_source_bytes(&self) -> u64 {
        self.estimated_source_bytes
    }

    /// Conservative source-token estimate for manifest construction.
    pub const fn estimated_source_tokens(&self) -> u64 {
        self.estimated_source_tokens
    }

    /// Inclusive session sequence covered by the resulting checkpoint.
    pub const fn through_sequence(&self) -> i64 {
        self.through_sequence
    }

    /// SHA-256 binding the parent summary and every newly opened source block.
    pub fn source_hash(&self) -> &str {
        &self.source_hash
    }
}

/// Durable result of one exact context-checkpoint append.
#[derive(Clone, Debug)]
pub struct AiPersistedContextCheckpoint {
    pub(super) checkpoint_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) token_estimate: i64,
    pub(super) lease: AiRunLease,
}

impl AiPersistedContextCheckpoint {
    /// Context checkpoint identifier.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Inclusive session sequence covered by the checkpoint.
    pub const fn through_sequence(&self) -> i64 {
        self.through_sequence
    }

    /// Exact chained source hash.
    pub fn source_hash(&self) -> &str {
        &self.source_hash
    }

    /// Authoritative provider output-token observation.
    pub const fn token_estimate(&self) -> i64 {
        self.token_estimate
    }

    /// Renewed lease proof required by the next run operation.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes this result into its renewed lease.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Opened latest valid checkpoint for bounded context assembly.
pub struct AiLoadedContextCheckpoint {
    pub(super) checkpoint_id: Uuid,
    pub(super) through_sequence: i64,
    pub(super) source_hash: String,
    pub(super) token_estimate: i64,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) summary: String,
    pub(super) parent_checkpoint_id: Option<Uuid>,
    pub(super) source_messages: Vec<AiContextSourceMessage>,
    pub(super) lease: AiRunLease,
}

impl fmt::Debug for AiLoadedContextCheckpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AiLoadedContextCheckpoint")
            .field("checkpoint_id", &self.checkpoint_id)
            .field("through_sequence", &self.through_sequence)
            .field("source_hash", &self.source_hash)
            .field("token_estimate", &self.token_estimate)
            .field("provider_kind", &self.provider_kind)
            .field("provider_model", &self.provider_model)
            .field("parent_checkpoint_id", &self.parent_checkpoint_id)
            .field("source_message_count", &self.source_messages.len())
            .finish_non_exhaustive()
    }
}

impl AiLoadedContextCheckpoint {
    /// Context checkpoint identifier.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Inclusive covered session sequence.
    pub const fn through_sequence(&self) -> i64 {
        self.through_sequence
    }

    /// Exact chained source hash.
    pub fn source_hash(&self) -> &str {
        &self.source_hash
    }

    /// Provider output-token observation stored with the summary.
    pub const fn token_estimate(&self) -> i64 {
        self.token_estimate
    }

    /// Provider family that produced the summary.
    pub fn provider_kind(&self) -> &str {
        &self.provider_kind
    }

    /// Provider model that produced the summary.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Opened, untrusted summary text for trusted context assembly.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// Prior checkpoint in the chained compaction input, when present.
    pub const fn parent_checkpoint_id(&self) -> Option<Uuid> {
        self.parent_checkpoint_id
    }

    /// Direct message sources added by this compaction step.
    pub fn source_messages(&self) -> &[AiContextSourceMessage] {
        &self.source_messages
    }

    /// Renewed current lease returned by the load checkpoint.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes this result into its renewed lease.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}
